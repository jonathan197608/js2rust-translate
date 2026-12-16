//! P2-c callsite shape scan — per-(function, param) argument-form census
//! over the corpus, feeding the marshalling-kind derivation in
//! `config::kinds_from_sig`.
//!
//! What the scan answers (and why): a bare-args row whose sig carries an
//! `&str` JSON-text wire overloads four call-site flavors the sig cannot
//! express — the compile-time static literal (`JsonLit`), a value that
//! serializes at run time (`Json` / `JsonProj`: the marshalling arms are
//! the same `to_string` shape, the emitter's local-type dispatch picks the
//! subform), the raw `extra` passthrough (`Extra`), and the argument a
//! call site OMITS (the falsy-default `Opt*` contract the typing facts
//! cannot see — a bare facts `String` does not disprove an omitted site,
//! the discovery that rolled back batch P2-b).
//!
//! The census is O(corpus): one oxc parse per JS file, one AST walk, a
//! per-target-name argument matcher. It runs at config load for exactly
//! the rows that need it (empty `args` + an `&str` wire over a
//! value-shaped facts type, or an empty `args` row whose facts are
//! scalars but whose omission behavior is unknown), so a corpus without
//! bare rows pays nothing.
//!
//! Fail-closed posture: a parse error in one file skips that file (the
//! census is evidence, not a gate); a target never seen in the corpus has
//! no census entry and `kinds_from_sig` keeps its spelled args.
//!
//! P3-1a — S/M/T/X boundary evidence: alongside the form counters, every
//! OBJECT argument contributes a top-level key-set fingerprint (sorted
//! keys joined with `+`; property VALUES may be dynamic — a shape only
//! needs static KEYS), and every ARRAY argument contributes per-element
//! fingerprints for its statically-keyed object elements. Unknown shapes
//! (computed keys, spreads, non-recordable elements) count into dedicated
//! counters (`dyn_key_objs` / `dyn_elem_arrays`) instead of corrupting a
//! fingerprint. This is the acceptance-grade replacement for the
//! provisional python census in BOUNDARY_STATIC_PLAN.md: single distinct
//! key set = the S cluster evidence, many distinct sets with every site
//! known = the T transport boundary, unknown keys = the M/X risk signal.
//! The form counters and `single_form` derivation are untouched.

use std::collections::BTreeMap;
use std::path::Path;

use oxc::allocator::Allocator;
use oxc::ast::ast::{CallExpression, Expression};
use oxc::ast_visit::{Visit, walk};
use oxc::parser::Parser;
use oxc::span::SourceType;

/// One argument slot's observed forms over every call site that names the
/// target function.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ParamShapes {
    /// `f({}, "x")` — the argument is a pure object/array LITERAL (every
    /// member recursively a literal): the `JsonLit` compile-time form.
    pub literals: usize,
    /// Any other expression — identifiers, member chains, calls, template
    /// literals, literals with dynamic members: the run-time serialization
    /// form (`Json`).
    pub dynamics: usize,
    /// The argument is the bare identifier `extra` — the route payload
    /// passed through raw (`Extra`).
    pub extras: usize,
    /// P3-1a: object arguments whose keys are all statically named
    /// (identity shorthand counts under its identifier; values may be
    /// any expression) — the fingerprint (sorted keys joined with `+`,
    /// an EMPTY object is the empty string) -> observed site count.
    pub key_sets: BTreeMap<String, usize>,
    /// P3-1a: object arguments with at least one unknown key (computed
    /// key or a spread member) — the M-candidate / X-risk observation.
    pub dyn_key_objs: usize,
    /// P3-1a: array arguments — every statically-keyed object element
    /// contributes its fingerprint here (keys may repeat across sites;
    /// each element counts once).
    pub elem_key_sets: BTreeMap<String, usize>,
    /// P3-1a: array arguments with at least one unknown element (a
    /// computed-key/spread member object, a hole, a spread element, or a
    /// MIX of object and scalar elements). A pure scalar-literal array is
    /// NOT unknown (it is the typed-list observation) and records nothing.
    pub dyn_elem_arrays: usize,
}

impl ParamShapes {
    /// The single derivable flavor, or `None` when the census mixes forms
    /// or saw nothing. ONLY the pure-literal form derives to `JsonLit` —
    /// a dynamic form is deliberately NOT derived: the dynamic flavor
    /// (`JsonProj`/`Json`) rebuilds the value through the emitter's
    /// local-type dispatch, and the JsonLit arm's string extraction
    /// silently destroys structure on a dynamic chain (route 170 lost
    /// signAgreNo while still compiling). Dynamic rows keep spelled args.
    fn single_form(&self) -> Option<Form> {
        if self.literals > 0 && self.dynamics == 0 && self.extras == 0 {
            Some(Form::TextJson)
        } else if self.extras > 0 && self.literals == 0 && self.dynamics == 0 {
            Some(Form::Extra)
        } else {
            None
        }
    }

    pub fn flavor(&self) -> Option<&'static str> {
        match self.single_form()? {
            Form::TextJson => Some("JsonLit"),
            Form::Extra => Some("Extra"),
        }
    }
}

enum Form {
    TextJson,
    Extra,
}

/// The census result: JS name -> per-param shape counters, plus the arity
/// histogram (the omission evidence: slot i is OMITTED at some site iff
/// that site passed fewer than i+1 arguments — JS omits only at the tail,
/// so the minimum over the histogram marks every slot at or above it).
#[derive(Debug, Default)]
pub struct CallSiteShapes {
    map: BTreeMap<String, FnShapes>,
}

#[derive(Debug, Default)]
pub struct FnShapes {
    slots: Vec<ParamShapes>,
    /// argument-count histogram: n_args -> site count.
    arities: BTreeMap<usize, usize>,
    sites: usize,
}

impl FnShapes {
    /// Every slot at index >= the minimal observed arity is omitted by at
    /// least one call site (the falsy-default contract).
    pub fn min_arity(&self) -> usize {
        self.arities.keys().next().copied().unwrap_or(0)
    }

    pub fn sites(&self) -> usize {
        self.sites
    }

    /// The per-slot form counters (index = argument position).
    pub fn slots(&self) -> &[ParamShapes] {
        &self.slots
    }

    /// `true` when some call site omitted slot i (passed fewer than i+1
    /// arguments) — JS omits only at the tail, so a slot at or above the
    /// minimal observed arity is omitted by at least one site.
    pub fn slot_omitted(&self, i: usize) -> bool {
        self.arities.keys().any(|n| *n <= i)
    }
}

impl CallSiteShapes {
    /// The census for `js_name`; `None` when no call site was seen at all.
    pub fn shapes(&self, js_name: &str) -> Option<&FnShapes> {
        self.map.get(js_name)
    }

    /// Test constructor: one named function's slot forms plus the minimal
    /// observed arity (the omission evidence).
    #[cfg(test)]
    pub fn for_test(name: &str, slots: Vec<ParamShapes>, min_arity: usize) -> Self {
        let mut c = CallSiteShapes::default();
        c.map.insert(
            name.to_string(),
            FnShapes {
                slots,
                arities: [(min_arity, 1)].into_iter().collect(),
                sites: 1,
            },
        );
        c
    }
}

/// Run the census for the given target JS names over the corpus tree.
///
/// `root` is the corpus root (the `[corpus] root`, e.g. `../../graph`);
/// every `*.js` file under it is parsed once. The JS names are matched on
/// bare callee identifiers — the same resolution the translator's call
/// dispatch uses (an `ImportSpecifier` binding counts). A parse failure
/// skips the file (the census degrades to fewer observations, never to
/// wrong ones — an unseen target keeps its spelled args).
pub fn scan(root: &Path, js_names: &[String]) -> CallSiteShapes {
    let mut out = CallSiteShapes::default();
    if js_names.is_empty() {
        return out;
    }
    let mut files = Vec::new();
    collect_js_files(root, &mut files);
    for path in files {
        let Ok(source) = std::fs::read_to_string(&path) else {
            continue;
        };
        let rel_name = path.to_string_lossy().replace('\\', "/");
        parse_and_visit(&source, &rel_name, js_names, &mut out);
    }
    out
}

/// Parse one source file and fold its call sites into the census. A
/// parse failure (or a `.vue`/`.ts`-style type error) skips the file —
/// the census degrades to fewer observations, never to wrong ones.
fn parse_and_visit(source: &str, file_name: &str, js_names: &[String], out: &mut CallSiteShapes) {
    let allocator = Allocator::default();
    let source_type = SourceType::from_path(file_name).unwrap_or_default();
    let ret = Parser::new(&allocator, source, source_type).parse();
    if ret.fatal_error || !ret.diagnostics.is_empty() {
        return;
    }
    // An import binding may rename the target (`import {x as load}`) —
    // resolve the alias map for this file first.
    let aliases = import_aliases(&ret.program, js_names);
    let mut visitor = CallVisitor {
        targets: js_names,
        aliases: &aliases,
        census: out,
    };
    visitor.visit_program(&ret.program);
}

fn collect_js_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_js_files(&p, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("js") {
            out.push(p);
        }
    }
}

use oxc::ast::ast::Program;

fn import_aliases(program: &Program, js_names: &[String]) -> BTreeMap<String, String> {
    use oxc::ast::ast::ImportDeclarationSpecifier;
    let mut out = BTreeMap::new();
    for item in &program.body {
        if let oxc::ast::ast::Statement::ImportDeclaration(imp) = item {
            let Some(spec) = &imp.specifiers else {
                continue;
            };
            for s in spec {
                // `import { a as b }` census-matches local `b` to `a`.
                if let ImportDeclarationSpecifier::ImportSpecifier(is) = s {
                    let imported = is.imported.name();
                    if let Some(target) = js_names.iter().find(|n| n.as_str() == imported) {
                        out.insert(is.local.name.to_string(), target.clone());
                    }
                }
            }
        }
    }
    out
}

struct CallVisitor<'a> {
    targets: &'a [String],
    aliases: &'a BTreeMap<String, String>,
    census: &'a mut CallSiteShapes,
}

impl<'a> Visit<'a> for CallVisitor<'_> {
    fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
        if let Expression::Identifier(id) = &it.callee {
            let target = if self.targets.iter().any(|t| t == id.name.as_str()) {
                Some(id.name.to_string())
            } else {
                self.aliases.get(id.name.as_str()).cloned()
            };
            if let Some(name) = target {
                let entry = self.census.map.entry(name).or_default();
                let n_args = it.arguments.len();
                if n_args > entry.slots.len() {
                    entry.slots.resize(n_args, ParamShapes::default());
                }
                *entry.arities.entry(n_args).or_insert(0) += 1;
                entry.sites += 1;
                for (i, a) in it.arguments.iter().enumerate() {
                    let expr = match a.as_expression() {
                        Some(e) => e,
                        None => {
                            entry.slots[i].dynamics += 1;
                            continue;
                        }
                    };
                    match classify(expr) {
                        Class::Literal => entry.slots[i].literals += 1,
                        Class::Dynamic => entry.slots[i].dynamics += 1,
                        Class::Extra => entry.slots[i].extras += 1,
                    }
                    fingerprint_arg(expr, &mut entry.slots[i]);
                }
            }
        }
        walk::walk_call_expression(self, it);
    }
}

enum Class {
    Literal,
    Dynamic,
    Extra,
}

fn classify(expr: &Expression<'_>) -> Class {
    match expr {
        Expression::Identifier(id) if id.name.as_str() == "extra" => Class::Extra,
        Expression::ObjectExpression(_) | Expression::ArrayExpression(_) => {
            if is_static_literal(expr) {
                Class::Literal
            } else {
                Class::Dynamic
            }
        }
        _ => Class::Dynamic,
    }
}

/// Recursively literal: object/array/string/number/boolean/null members
/// only. A dynamic member (call, identifier, member chain, template with
/// holes) makes the whole argument a run-time serialization form.
fn is_static_literal(expr: &Expression<'_>) -> bool {
    match expr {
        Expression::StringLiteral(_)
        | Expression::NumericLiteral(_)
        | Expression::BooleanLiteral(_)
        | Expression::NullLiteral(_)
        | Expression::BigIntLiteral(_) => true,
        Expression::ObjectExpression(o) => o.properties.iter().all(|p| match p {
            oxc::ast::ast::ObjectPropertyKind::ObjectProperty(prop) => match &prop.value {
                Expression::ObjectExpression(_) | Expression::ArrayExpression(_) => {
                    is_static_literal(&prop.value)
                }
                Expression::StringLiteral(_)
                | Expression::NumericLiteral(_)
                | Expression::BooleanLiteral(_)
                | Expression::NullLiteral(_)
                | Expression::BigIntLiteral(_) => true,
                _ => false,
            },
            _ => false,
        }),
        Expression::ArrayExpression(a) => a.elements.iter().all(|e| match e.as_expression() {
            Some(el) => match el {
                Expression::ObjectExpression(_) | Expression::ArrayExpression(_) => {
                    is_static_literal(el)
                }
                Expression::StringLiteral(_)
                | Expression::NumericLiteral(_)
                | Expression::BooleanLiteral(_)
                | Expression::NullLiteral(_)
                | Expression::BigIntLiteral(_) => true,
                _ => false,
            },
            None => false,
        }),
        _ => false,
    }
}

/// The top-level key-set fingerprint of an object literal: the sorted
/// property names joined with `+` (`""` for an empty object). `None`
/// when at least one key is unknown — a computed key or a spread member
/// (property VALUES are irrelevant; a shape only needs static keys).
fn object_key_fp(o: &oxc::ast::ast::ObjectExpression<'_>) -> Option<String> {
    let mut keys = Vec::with_capacity(o.properties.len());
    for p in &o.properties {
        match p {
            oxc::ast::ast::ObjectPropertyKind::ObjectProperty(prop) => match &prop.key {
                oxc::ast::ast::PropertyKey::StaticIdentifier(id) => keys.push(id.name.to_string()),
                oxc::ast::ast::PropertyKey::StringLiteral(s) => keys.push(s.value.to_string()),
                _ => return None,
            },
            oxc::ast::ast::ObjectPropertyKind::SpreadProperty(_) => return None,
        }
    }
    keys.sort();
    Some(keys.join("+"))
}

/// P3-1a: fold one argument's shape evidence into its slot counters.
/// Object / array arguments only; every other form (identifiers, calls,
/// member chains — the run-time value forms) has no local shape to
/// record (the INFER side resolves those).
fn fingerprint_arg(expr: &Expression<'_>, slot: &mut ParamShapes) {
    match expr {
        Expression::ObjectExpression(o) => match object_key_fp(o) {
            Some(fp) => *slot.key_sets.entry(fp).or_insert(0) += 1,
            None => slot.dyn_key_objs += 1,
        },
        Expression::ArrayExpression(a) => {
            let mut unknown = false;
            let mut n_obj = 0;
            let mut n_scalar = 0;
            for el in &a.elements {
                match el.as_expression() {
                    // A hole (`[, x]`) or a spread element: unknown shape.
                    None => unknown = true,
                    Some(e) => match e {
                        Expression::ObjectExpression(o) => {
                            n_obj += 1;
                            match object_key_fp(o) {
                                Some(fp) => *slot.elem_key_sets.entry(fp).or_insert(0) += 1,
                                None => unknown = true,
                            }
                        }
                        Expression::StringLiteral(_)
                        | Expression::NumericLiteral(_)
                        | Expression::BooleanLiteral(_)
                        | Expression::NullLiteral(_)
                        | Expression::BigIntLiteral(_) => n_scalar += 1,
                        _ => unknown = true,
                    },
                }
            }
            // A pure scalar-literal array (the typed-list observation)
            // records nothing. Everything else with an unknown member —
            // or a hetero object+scalar mix — flags the slot.
            if unknown || (n_obj > 0 && n_scalar > 0) {
                slot.dyn_elem_arrays += 1;
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan_source(src: &str, name: &str) -> CallSiteShapes {
        let names = vec![name.to_string()];
        let mut out = CallSiteShapes::default();
        parse_and_visit(src, "probe.js", &names, &mut out);
        out
    }

    fn slot(src: &str, name: &str, i: usize) -> ParamShapes {
        let c = scan_source(src, name);
        c.shapes(name).unwrap().slots()[i].clone()
    }

    #[test]
    fn static_keys_dynamic_values_fingerprint() {
        let s = slot("golang('x', {a: 1, b: c})", "golang", 1);
        assert_eq!(s.literals, 0);
        assert_eq!(s.dynamics, 1);
        assert_eq!(s.key_sets.get("a+b"), Some(&1));
        assert_eq!(s.dyn_key_objs, 0);
    }

    #[test]
    fn static_literal_arg_has_both_form_and_fingerprint() {
        let s = slot("golang('x', {a: 1, b: 's'})", "golang", 1);
        assert_eq!(s.literals, 1);
        assert_eq!(s.key_sets.get("a+b"), Some(&1));
    }

    #[test]
    fn empty_object_fingerprint_is_empty_string() {
        let s = slot("golang('x', {})", "golang", 1);
        assert_eq!(s.key_sets.get(""), Some(&1));
    }

    #[test]
    fn shorthand_and_string_keys_count() {
        let s = slot("golang('x', {'x-y': 1, a, b: 3})", "golang", 1);
        assert_eq!(s.key_sets.get("a+b+x-y"), Some(&1));
    }

    #[test]
    fn computed_key_and_spread_are_unknown() {
        let s = slot("golang('x', {[k]: 1})", "golang", 1);
        assert_eq!(s.dyn_key_objs, 1);
        assert!(s.key_sets.is_empty());
        let s2 = slot("golang('x', {...payload})", "golang", 1);
        assert_eq!(s2.dyn_key_objs, 1);
        assert_eq!(s2.dynamics, 1);
        assert!(s2.key_sets.is_empty());
    }

    #[test]
    fn array_elements_fingerprint_per_element() {
        let s = slot(
            "redisHSet('k', [{a: 1, b: q}, {a: 2}, {b: 3}])",
            "redisHSet",
            1,
        );
        assert_eq!(s.elem_key_sets.get("a+b"), Some(&1));
        assert_eq!(s.elem_key_sets.get("a"), Some(&1));
        assert_eq!(s.elem_key_sets.get("b"), Some(&1));
        assert_eq!(s.dyn_elem_arrays, 0);
    }

    #[test]
    fn pure_scalar_array_records_nothing() {
        let s = slot(
            "queryPhoneSerialNumber(['a', 'b'])",
            "queryPhoneSerialNumber",
            0,
        );
        assert!(s.elem_key_sets.is_empty());
        assert_eq!(s.dyn_elem_arrays, 0);
    }

    #[test]
    fn mixed_object_scalar_array_flags_unknown() {
        let s = slot("redisHSet('k', [{a: 1}, 'x'])", "redisHSet", 1);
        assert_eq!(s.elem_key_sets.get("a"), Some(&1));
        assert_eq!(s.dyn_elem_arrays, 1);
    }

    #[test]
    fn import_alias_target_is_censused() {
        let c = scan_source(
            "import {golang as go} from 'AsyncPub';\n\ngo('x', {a: 1});",
            "golang",
        );
        let s = &c.shapes("golang").unwrap().slots()[1];
        assert_eq!(s.key_sets.get("a"), Some(&1));
    }

    /// Acceptance-grade rerun of the provisional python census
    /// (BOUNDARY_STATIC_PLAN.md section A) against the real corpus:
    /// `golang`'s payload slot must show the transport-boundary shape
    /// (many distinct key sets, high static-key coverage). Ignored by
    /// default — it reads the repo-relative corpus tree.
    #[test]
    #[ignore = "corpus-recon: run with cargo test -p js2rust-translate -- --ignored"]
    fn golang_payload_transport_boundary_shape() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../graph");
        let c = scan(&root, &["golang".to_string()]);
        let f = c.shapes("golang").expect("golang census");
        let slot = &f.slots()[1];
        let static_key_sites: usize = slot.key_sets.values().sum();
        let distinct = slot.key_sets.len();
        assert!(f.sites() >= 230, "golang site count dropped: {}", f.sites());
        assert!(
            static_key_sites >= 100,
            "static-key sites dropped: {}",
            static_key_sites
        );
        assert!(
            distinct >= 60,
            "distinct payload shapes dropped: {}",
            distinct
        );
        assert_eq!(slot.dyn_key_objs, 0, "computed-key golang payload appeared");
    }
}
