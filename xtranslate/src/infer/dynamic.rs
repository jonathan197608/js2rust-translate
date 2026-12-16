//! D7 dynamic boundaries (decided 2026-11-27, option A).
//!
//! A function is a *dynamic boundary* when some `return` expression traces back
//! to a value the corpus cannot type statically: `JSON.parse`, an unresolved
//! (host) call, or a local initialised from either. For such functions the
//! solved return type is meaningless to callers — in `js/async.js`,
//! `golang`/`graphql` return `false` on one branch and `resp.x` on another, so
//! monomorphic solving chains 500+ call sites into one class.
//!
//! Under D7 the boundary function keeps its own ret evidence (diagnostics), but
//! its ret is not unified with any call site; callers see ⊥ and the projection
//! layer assigns the real type. Boundaries and their trigger reason are
//! reported, so the decision stays auditable.

use std::collections::{BTreeMap, HashMap, HashSet};

use oxc::allocator::Allocator;
use oxc::ast::ast::*;
use oxc::ast_visit::Visit;
use oxc::parser::Parser as OxcParser;
use oxc::span::SourceType;

use js2rust::symbol_table::SymbolTable;

use super::engine::{CorpusFile, FnNode, collect_top_level, resolve_callee_in};

#[derive(Default)]
pub struct Boundaries {
    pub fns: HashSet<String>,
    /// fn → trigger substring (the return expression shape that decided it).
    pub reasons: BTreeMap<String, String>,
}

/// Iterate to a fixpoint: a caller becomes a boundary once it returns a value
/// produced by an already-known boundary.
pub fn mark(st: &SymbolTable, files: &[CorpusFile]) -> Boundaries {
    let mut out = Boundaries::default();

    loop {
        let mut changed = false;
        for file in files {
            let (imports, local_fns) = env_for(st, &file.rel);
            let allocator = Allocator::default();
            let stype = SourceType::from_path(&file.rel).unwrap_or_default();
            let ret = OxcParser::new(&allocator, &file.src, stype).parse();
            if ret.fatal_error {
                continue;
            }
            let mut nodes: HashMap<String, FnNode<'_>> = HashMap::new();
            collect_top_level(&ret.program.body, &mut nodes);

            for (name, node) in &nodes {
                let unique = local_fns.get(name).cloned().unwrap_or_else(|| name.clone());
                if out.fns.contains(&unique) {
                    continue;
                }
                let mut scan = DynScan {
                    st,
                    imports: &imports,
                    local_fns: &local_fns,
                    dynamic: &out.fns,
                    params: HashSet::new(),
                    dyn_locals: HashSet::new(),
                    hit: None,
                };
                let (params, stmts, expr_ret) = fn_parts(node);
                scan.params = params.into_iter().collect();
                // Two passes: a local may be initialised after it is first used
                // in source order but still feed the final return.
                for _ in 0..2 {
                    for stmt in stmts {
                        scan.visit_statement(stmt);
                    }
                    if let Some(e) = expr_ret {
                        scan.visit_expression(e);
                    }
                }
                if let Some(why) = scan.hit {
                    out.fns.insert(unique.clone());
                    out.reasons.insert(unique, why);
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }
    out
}

fn env_for(
    st: &SymbolTable,
    rel: &str,
) -> (HashMap<String, (String, String)>, HashMap<String, String>) {
    let mut imports = HashMap::new();
    let mut local_fns = HashMap::new();
    if let Some(entry) = st.file(rel) {
        for ib in &entry.imports {
            if let Some(sf) = &ib.source_file {
                if let Some(m) = st.module_of_path(sf) {
                    imports.insert(ib.local_name.clone(), (m, ib.imported_name.clone()));
                }
            }
        }
        for &i in &entry.fn_indices {
            let f = &st.fns[i];
            local_fns.insert(f.js_name.clone(), f.unique_name.clone());
        }
    } else {
        for f in st.fns.iter().filter(|f| f.rel_path == rel) {
            local_fns.insert(f.js_name.clone(), f.unique_name.clone());
        }
    }
    (imports, local_fns)
}

fn fn_parts<'b>(
    node: &'b FnNode<'b>,
) -> (Vec<String>, &'b [Statement<'b>], Option<&'b Expression<'b>>) {
    match node {
        FnNode::Func(f) => {
            let params = f
                .params
                .items
                .iter()
                .filter_map(|p| p.pattern.get_identifier_name().map(|n| n.to_string()))
                .collect();
            let stmts = f.body.as_deref().map(|b| &b.statements[..]).unwrap_or(&[]);
            (params, stmts, None)
        }
        FnNode::Arrow(a) => {
            let params = a
                .params
                .items
                .iter()
                .filter_map(|p| p.pattern.get_identifier_name().map(|n| n.to_string()))
                .collect();
            match &a.body {
                ArrowFunctionBody::FunctionBody(b) => (params, &b.statements[..], None),
                other => (params, &[][..], Some(other.to_expression())),
            }
        }
    }
}

struct DynScan<'a> {
    st: &'a SymbolTable,
    imports: &'a HashMap<String, (String, String)>,
    local_fns: &'a HashMap<String, String>,
    dynamic: &'a HashSet<String>,
    params: HashSet<String>,
    dyn_locals: HashSet<String>,
    hit: Option<String>,
}

/// Builtins whose result type is known even though they are not corpus fns.
fn builtin_known(name: &str) -> Option<bool> {
    // Some(true)  = dynamic
    // Some(false) = statically typed
    //
    // R36: `JSON.parse` is STATIC now — it returns an object (infer.rs types
    // it `AnyObj`), so the access chain owns its fields. Keeping it in the
    // dynamic bucket marked every payload-parsing wrapper (`save`, `graphql`,
    // …) as a D7 boundary whose result had to be approximated per call site.
    match name {
        "JSON.stringify" | "String" | "Number" | "Boolean" | "parseInt" | "parseFloat"
        | "JSON.parse" | "Array.isArray" | "Number.isInteger" | "Number.isNaN" | "isNaN"
        | "isFinite" | "encodeURIComponent" | "decodeURIComponent" | "typeof" => Some(false),
        // String / Array methods whose result type follows the receiver: they
        // never introduce an opaque external payload, so a variable reassigned
        // from one (`format = format.replace(..)`) is NOT a dynamic source.
        // Missing these marked `getTimeWithFormat` as a D7 boundary purely
        // because it reformats its own parameter.
        "replace" | "replaceAll" | "split" | "substring" | "substr" | "slice" | "trim"
        | "trimStart" | "trimEnd" | "padStart" | "padEnd" | "toUpperCase" | "toLowerCase"
        | "concat" | "charAt" | "indexOf" | "lastIndexOf" | "includes" | "startsWith"
        | "endsWith" | "repeat" | "join" | "toString" | "valueOf" | "push" | "pop" | "shift"
        | "unshift" | "splice" | "reverse" | "sort" | "filter" | "map" | "forEach" | "find"
        | "findIndex" | "some" | "every" | "reduce" | "flat" | "flatMap" | "hasOwnProperty"
        | "test" | "exec" => Some(false),
        // P3-3c-2 (contactDate): the DATE instance methods answer
        // PRIMITIVES (a number/string), so a local built from one
        // (`const year = now.getFullYear()`) never carries an opaque
        // external payload. Missing this family marked every
        // getFormattedDate-shaped helper a D7 boundary, and the D7 arm
        // then smeared the CALLER FILE's order projection over every
        // field it fed (`params.contactDate <- Obj(<the file's Route>)`
        // — 4 files, the whole evidence_incomplete class).
        | "getFullYear" | "getUTCFullYear" | "getMonth" | "getUTCMonth" | "getDate"
        | "getUTCDate" | "getDay" | "getUTCDay" | "getHours" | "getUTCHours" | "getMinutes"
        | "getUTCMinutes" | "getSeconds" | "getUTCSeconds" | "getMilliseconds"
        | "getUTCMilliseconds" | "getTime" | "getTimezoneOffset" | "toISOString" | "toJSON"
        | "toDateString" | "toTimeString" | "toLocaleDateString" | "toLocaleTimeString"
        | "toLocaleString"
        // Number instance: string-formatted primitives.
        | "toFixed" | "toPrecision" | "toExponential"
        // String/Array instance leftovers of the same primitive family.
        | "at" | "normalize" | "keys" | "values" | "entries" => Some(false),
        // Date STATICS answer numbers. The named-namespace guard below
        // exempted `Date` from prop recursion but never matched the
        // bare statics, so `Date.now()` fell through to the resolver,
        // stayed unresolved and marked getInvalidTime-shaped helpers
        // dynamic.
        "Date.now" | "Date.parse" | "Date.UTC" => Some(false),
        _ if name.starts_with("Math.") => Some(false),
        _ if name.starts_with("Object.") => Some(false),
        _ => {
            // `format.replace(..)` — the receiver is a VALUE, not a module, so
            // judge by the method name alone. Module receivers (JSON/Math/…)
            // were already matched above and must not be re-judged here.
            if let Some((recv, prop)) = name.rsplit_once('.') {
                if !matches!(
                    recv,
                    "JSON" | "Math" | "Object" | "Number" | "String" | "Array" | "RegExp" | "Date"
                ) {
                    return builtin_known(prop);
                }
            }
            None
        }
    }
}

impl<'a> DynScan<'a> {
    fn dyn_expr(&mut self, e: &Expression<'_>) -> bool {
        match e {
            Expression::Identifier(id) => {
                // A plain parameter is typed by the projection layer, not here;
                // only locals that were fed by a dynamic source propagate.
                self.dyn_locals.contains(id.name.as_str())
            }
            Expression::ParenthesizedExpression(p) => self.dyn_expr(&p.expression),
            Expression::AwaitExpression(a) => self.dyn_expr(&a.argument),
            Expression::LogicalExpression(l) => self.dyn_expr(&l.left) || self.dyn_expr(&l.right),
            Expression::ConditionalExpression(c) => {
                self.dyn_expr(&c.consequent) || self.dyn_expr(&c.alternate)
            }
            Expression::SequenceExpression(s) => s
                .expressions
                .last()
                .map(|x| self.dyn_expr(x))
                .unwrap_or(false),
            Expression::ArrayExpression(a) => a
                .elements
                .iter()
                .filter_map(|el| el.as_expression())
                .any(|x| self.dyn_expr(x)),
            Expression::ObjectExpression(o) => o.properties.iter().any(|p| match p {
                ObjectPropertyKind::ObjectProperty(p) => self.dyn_expr(&p.value),
                ObjectPropertyKind::SpreadProperty(s) => self.dyn_expr(&s.argument),
            }),
            Expression::TemplateLiteral(t) => t.expressions.iter().any(|x| self.dyn_expr(x)),
            Expression::StaticMemberExpression(m) => self.dyn_expr(&m.object),
            Expression::ComputedMemberExpression(m) => self.dyn_expr(&m.object),
            // `res?.java` — the optional link does not change where the value
            // comes from. Missing this arm left the `java`/`funcScript`
            // gateways unmarked, so their free-JSON parameters were then
            // reported as polymorphic corpus defects.
            Expression::ChainExpression(c) => match c.expression.member_expression() {
                Some(m) => self.dyn_expr(m.object()),
                // A call inside a chain (`a?.(...)`) is itself dynamic.
                None => true,
            },
            Expression::CallExpression(call) => {
                let name = callee_label(&call.callee);
                // A resolvable CORPUS callee wins over the builtin table:
                // a corpus fn that happens to share a method name
                // (`split`, `getTime`, …) must follow its own D7 class,
                // not the builtin's static answer.
                match resolve_callee_in(self.st, self.imports, self.local_fns, &call.callee) {
                    Some(unique) => self.dynamic.contains(&unique),
                    // Unresolved callee: the builtin table says whether the
                    // primitive method family introduces anything opaque;
                    // everything else is an opaque host call.
                    None => builtin_known(&name).unwrap_or(true),
                }
            }
            _ => false,
        }
    }
}

impl<'a, 'b> Visit<'b> for DynScan<'a> {
    fn visit_function(&mut self, _it: &Function<'b>, _flags: oxc::syntax::scope::ScopeFlags) {}
    fn visit_arrow_function_expression(&mut self, _it: &ArrowFunctionExpression<'b>) {}

    fn visit_variable_declarator(&mut self, it: &VariableDeclarator<'b>) {
        if let (Some(name), Some(init)) = (it.id.get_identifier_name(), it.init.as_ref()) {
            if self.dyn_expr(init) {
                self.dyn_locals.insert(name.to_string());
            }
        }
        oxc::ast_visit::walk::walk_variable_declarator(self, it);
    }

    fn visit_assignment_expression(&mut self, it: &AssignmentExpression<'b>) {
        if let AssignmentTarget::AssignmentTargetIdentifier(id) = &it.left {
            if self.dyn_expr(&it.right) {
                self.dyn_locals.insert(id.name.to_string());
            }
        }
        oxc::ast_visit::walk::walk_assignment_expression(self, it);
    }

    fn visit_return_statement(&mut self, it: &ReturnStatement<'b>) {
        if let Some(arg) = &it.argument {
            if self.dyn_expr(arg) {
                self.hit = Some(match arg {
                    Expression::CallExpression(_) => "return <dynamic call>".into(),
                    Expression::StaticMemberExpression(_) => "return <member of dynamic>".into(),
                    Expression::Identifier(_) => "return <dynamic local>".into(),
                    _ => "return <dynamic expr>".into(),
                });
            }
        }
        oxc::ast_visit::walk::walk_return_statement(self, it);
    }
}

fn callee_label(callee: &Expression<'_>) -> String {
    match callee {
        Expression::Identifier(id) => id.name.to_string(),
        Expression::StaticMemberExpression(m) => match &m.object {
            Expression::Identifier(o) => format!("{}.{}", o.name, m.property.name),
            _ => m.property.name.to_string(),
        },
        _ => "<expr>".into(),
    }
}
