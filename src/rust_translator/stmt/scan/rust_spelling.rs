//! Unique rust-spelling scan: the JS binding names of a function body, in
//! declaration order, mapped to pairwise-UNIQUE snake_case spellings.
//!
//! `rust_ident` normalizes camelCase JS names to snake_case. Two DIFFERENT JS
//! names can normalize to the same spelling (`stayTime` and `stay_time`,
//! routes/201.js — distinct JS bindings with distinct types). Emitting both
//! under one spelling made the later binding shadow the earlier one at the
//! RUST level while every JS reference still resolved by its own name — the
//! Num local silently became the OptStr local and the comparisons broke
//! (E0308 stay_time < 86400000). This scan suffixes the LATER declaration
//! (`_2`, then `_3`, …) so each JS name maps to exactly one distinct emitted
//! binding; scope lookup stays keyed by the JS name, and `RouteCtx::rust_name`
//! hands every emission site the unique spelling.
use super::super::*;
use oxc::ast::ast::Statement;
use oxc::ast_visit::{Visit, walk};

/// Walk one function's params + body and return `(js_name, unique_rust_spelling)`
/// pairs.
///
/// Declaration order matters: bindings are collected in source order (the
/// visitor records `span.start`), so a collision resolves in favour of the
/// EARLIER declaration — the later name gets the suffix. The same JS name
/// declared twice (`let x;` … `let x;`) keeps ONE spelling (a JS
/// re-declaration, not a collision). Identifier-only bindings: destructuring
/// LEAVES are collected too (a route entry destructures the `extra` object
/// in its SIGNATURE — `route(code, {test_days, ...})` — and those bindings
/// live outside `body.statements`), but renamed/nested destructure shapes
/// beyond plain identifier leaves are not translated today anyway.
pub(crate) fn scan_rust_spelling(
    params: Option<&oxc::ast::ast::FormalParameters<'_>>,
    stmts: &[Statement<'_>],
) -> Vec<(String, String)> {
    let mut scan = Scan { names: Vec::new() };
    if let Some(ps) = params {
        for p in &ps.items {
            scan.visit_formal_parameter(p);
        }
    }
    for s in stmts {
        scan.visit_statement(s);
    }
    scan.names.sort_by_key(|(start, _)| *start);

    let mut taken: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut out = Vec::with_capacity(scan.names.len());
    for (_, js) in scan.names {
        if let Some(sp) = taken.get(&js) {
            // Same JS name seen again: keep its established spelling.
            out.push((js.clone(), sp.clone()));
            continue;
        }
        let base = binding_base_spelling(&js);
        // A spelling is free unless a DIFFERENT js name already claimed it.
        let spelling = if taken.values().any(|v| v == &base) {
            let mut n = 2;
            loop {
                let cand = format!("{base}_{n}");
                if !taken.values().any(|v| v == &cand) {
                    break cand;
                }
                n += 1;
            }
        } else {
            base
        };
        taken.insert(js.clone(), spelling.clone());
        out.push((js, spelling));
    }
    out
}

/// The base rust spelling of a JS BINDING name.
///
/// Unlike the stateless [`rust_ident`] — which leaves UPPER_SNAKE names
/// alone because a few call sites feed it NON-binding fragments (module-const
/// dynamic keys, rendered chain roots) — a binding must always satisfy
/// non_snake_case: a JS local `const EARTH_RADIUS_WGS84 = 6378137` is a
/// VARIABLE, not a Rust const, so it spells `earth_radius_wgs84`
/// (func/control_address_gps, DAY_OF_5_WORDS, SALE_TYPES, QYWX_LIST, ...).
/// The result re-runs keyword escaping so a converted name that collides
/// with a Rust keyword stays raw-escaped.
fn binding_base_spelling(js: &str) -> String {
    let base = rust_ident(js);
    let has_lower = base.chars().any(|c| c.is_lowercase());
    if has_lower {
        base
    } else {
        rust_ident(&crate::symbol_table::snake(&base))
    }
}

/// Public re-export for the lib-fn sig parser: the toml `sig` declares param
/// names in JS spelling (`SQL: String`) while the emitted fn must satisfy
/// non_snake_case — the decl text converts through the SAME function the body
/// spelling table uses, so the declared binding and the body references
/// always agree.
pub(crate) fn binding_spelling(js: &str) -> String {
    binding_base_spelling(js)
}

struct Scan {
    names: Vec<(u32, String)>,
}

impl<'a> Visit<'a> for Scan {
    fn visit_variable_declarator(&mut self, it: &oxc::ast::ast::VariableDeclarator<'a>) {
        if let Some(name) = it.id.get_identifier_name() {
            self.names.push((it.span.start, name.to_string()));
        }
        walk::walk_variable_declarator(self, it);
    }

    fn visit_formal_parameter(&mut self, it: &oxc::ast::ast::FormalParameter<'a>) {
        if let Some(name) = it.pattern.get_identifier_name() {
            self.names.push((it.span.start, name.to_string()));
        }
        walk::walk_formal_parameter(self, it);
    }

    fn visit_function(
        &mut self,
        it: &oxc::ast::ast::Function<'a>,
        flags: oxc::semantic::ScopeFlags,
    ) {
        if let Some(id) = &it.id {
            self.names.push((id.span.start, id.name.to_string()));
        }
        walk::walk_function(self, it, flags);
    }

    /// Destructure leaves (`const {a} = ..`, `route(code, {test_days})`,
    /// catch/array patterns): every `BindingIdentifier` leaf is a JS binding.
    /// Plain declarators/params collect TWICE (their own visitor pushes the
    /// identifier, then the walk descends into the binding pattern) — the
    /// spelling pass dedups by JS name, so the duplicate is harmless.
    fn visit_binding_pattern(&mut self, it: &oxc::ast::ast::BindingPattern<'a>) {
        if let oxc::ast::ast::BindingPattern::BindingIdentifier(id) = it {
            self.names.push((id.span.start, id.name.to_string()));
        }
        walk::walk_binding_pattern(self, it);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxc::allocator::Allocator;
    use oxc::parser::Parser;
    use oxc::span::SourceType;

    fn scan(src: &str) -> Vec<(String, String)> {
        let allocator = Allocator::default();
        let stype = SourceType::from_path("probe.js").unwrap_or_default();
        let ret = Parser::new(&allocator, src, stype).parse();
        assert!(ret.diagnostics.is_empty(), "{:?}", ret.diagnostics);
        scan_rust_spelling(None, &ret.program.body)
    }

    #[test]
    fn collision_suffixes_the_later_declaration() {
        // routes/201 shape: `stayTime` (Num) then `stay_time` (OptStr) —
        // both normalize to `stay_time`; the LATER one becomes `stay_time_2`.
        let out = scan("const stayTime = diff(x); let stay_time = y?.stay_time;");
        assert!(
            out.contains(&("stayTime".to_string(), "stay_time".to_string())),
            "{out:?}"
        );
        assert!(
            out.contains(&("stay_time".to_string(), "stay_time_2".to_string())),
            "{out:?}"
        );
    }

    #[test]
    fn destructured_entry_param_collides_with_body_decl() {
        // routes/63 shape: the route entry destructures `test_days` in its
        // SIGNATURE and the body declares `testDays` (Number(test_days)) —
        // both normalize to `test_days`; the body decl gets the suffix and
        // the template reference to the PARAM keeps the plain spelling.
        let out =
            scan("async function route(code, {test_days}) { const testDays = Number(test_days); }");
        assert!(
            out.contains(&("test_days".to_string(), "test_days".to_string())),
            "{out:?}"
        );
        assert!(
            out.contains(&("testDays".to_string(), "test_days_2".to_string())),
            "{out:?}"
        );
    }

    #[test]
    fn no_collision_keeps_plain_spellings() {
        let out = scan("let bizHallPk = 1; const staff_code = 2;");
        assert!(
            out.contains(&("bizHallPk".to_string(), "biz_hall_pk".to_string())),
            "{out:?}"
        );
        assert!(
            out.contains(&("staff_code".to_string(), "staff_code".to_string())),
            "{out:?}"
        );
    }
}
