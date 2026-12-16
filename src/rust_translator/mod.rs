//! rust_translator — M1 skeleton: translate simple gate-passing route handlers
//! from JS (oxc AST) to Rust.
//!
//! Module layout (per approved design):
//! - `mod.rs`          — public API: `RouteTranslator`, `TranslateOutcome`, entry points
//! - `env.rs`          — translation environment: variable scopes + route context
//! - `expr.rs`         — expression translation (template literals, member chains,
//!   route constructors, host calls, arithmetic, comparisons)
//! - `stmt.rs`         — statement translation (return, if/else, let/const decls,
//!   expression statements, await, pushLog etc.)
//! - `jsvalue.rs`      — the Value IR: JS-ish typed values the translator produces
//!   (Str / Num / Bool / RouteResult / OptStr / OptNum ...)
//! - `defer.rs`        — expression-level fallback: the L2 relaxation tier +
//!   the `resolve_expr_owned` boundary entry (P1)
//! - `error.rs`        — TranslateError taxonomy: gate-scope fallback categories
//!
//! M1 scope (acceptance = routes/51.js level):
//! - `const order = await load(code, fields)` -> typed projection struct
//! - optional chaining member chains on the projection (`.a?.b?.c`)
//! - string method calls covered by M1 acceptance: `endsWith`, `includes`
//! - if / else-if chains with JS truthiness semantics
//! - return of route constructors: newRoute / newDelay / newMsg / newSuccess
//! - await pushLog(code, "...")
//! - diff(...) host call
//!
//! Anything outside M1 scope raises TranslateError::Unsupported — the file
//! falls back to the stub handler (rquickjs keeps running it) instead of
//! blocking codegen for the other routes.

pub mod defer;
pub mod env;
pub mod error;
pub mod expr;
pub mod jsvalue;
pub mod lib_fn;
pub mod nested_fn;
#[cfg(test)]
mod regression_tests;
pub mod stmt;

use oxc::allocator::Allocator;
use oxc::ast::ast::Function;
use oxc::ast_visit::Visit;
use oxc::span::{GetSpan, SourceType};

pub use env::{RouteCtx, Scope};
pub use error::TranslateError;

/// Line number helper for diagnostics: byte offset -> 1-based line.
/// Previously duplicated verbatim in expr.rs and stmt.rs.
pub(crate) fn line_of(source: &str, offset: u32) -> usize {
    source.as_bytes()[..offset as usize]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
        + 1
}

/// Result of translating one route file.
#[derive(Debug, Clone)]
pub enum TranslateOutcome {
    /// Fully translated — Rust source of the handler function.
    Translated(String),
    /// Not translated — reason recorded for the translate report.
    Failed(TranslateError),
}

/// B5b: index of the fn body's last meaningful (non-empty) statement
/// when it is a `return` — the body then ends in the value expression
/// (tail form) and no implicit-return fallback is emitted. `None` for
/// anything else (a trailing `;` does not count as a statement).
///
/// B5 pass 2b (arm value formation): a trailing if/else-if/else chain
/// whose EVERY arm ends in a `return` carries the same contract — the
/// chain lowers to the fn's tail expression (each arm's trailing
/// `return X` becomes the arm value `X`), and the fallback stays off.
pub(crate) fn tail_return_index(stmts: &[oxc::ast::ast::Statement<'_>]) -> Option<usize> {
    // Hoisted nested `function`/`async function` declarations are lifted
    // out of the emitted fn body, so a trailing declaration is invisible
    // to the output — skip them (and empty statements) when locating the
    // last meaningful statement, exactly like `body_never_falls_through`.
    use oxc::ast::ast::Statement as St;
    let last = stmts
        .iter()
        .rposition(|s| !matches!(s, St::EmptyStatement(_) | St::FunctionDeclaration(_)))?;
    match &stmts[last] {
        oxc::ast::ast::Statement::ReturnStatement(_) => Some(last),
        // A fn-LEVEL throw is the body's last statement: it lowers to
        // `return Err(..)` / the `Err(..)` tail (B5b), so it is value-formable.
        oxc::ast::ast::Statement::ThrowStatement(_) => Some(last),
        oxc::ast::ast::Statement::IfStatement(it) if stmt::every_arm_ends_in_return(it) => {
            Some(last)
        }
        // B5 pass 2b (switch form): an all-single-return switch value-forms
        // the same way — each arm's `return X` becomes the arm value `X`,
        // and the bare match is the fn's tail expression.
        oxc::ast::ast::Statement::SwitchStatement(sw)
            if stmt::switch_all_arms_single_return(sw) =>
        {
            Some(last)
        }
        _ => None,
    }
}

/// B5b: translate the fn body statements with the tail-return flag set —
/// the LAST meaningful statement, when it is a `return`, lowers to the
/// fn's tail expression (no `return` keyword — clippy needless_return)
/// and the caller skips its implicit-return fallback tail (clippy
/// unreachable expression). Returns the emitted body.
pub(crate) fn translate_fn_body_with_tail_ret(
    stmts: &[oxc::ast::ast::Statement<'_>],
    ctx: &env::RouteCtx,
    scope: &mut env::Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    let tail = tail_return_index(stmts);
    let mut out = String::new();
    // N48a: statement-level lookahead merges a bare `let x;` with the
    // ADJACENT if/else single-assign pair into
    // `let x = if .. else ..;` (clippy needless_late_init on the emitted
    // tree). Safe fallback: the helper emits the bare decl alone on ANY
    // shape mismatch, so the merge is formatting-only. Never attempted on
    // tail-return positions (the merged span must not swallow the tail).
    let owned: Vec<&oxc::ast::ast::Statement<'_>> = stmts.iter().collect();
    let mut idx = 0usize;
    while idx < owned.len() {
        ctx.tail_expr_ret.set(tail == Some(idx));
        let merged = if idx + 1 < owned.len() && tail != Some(idx) && tail != Some(idx + 1) {
            stmt::try_merge_late_init(&owned[idx..], ctx, scope, fields_literal)?
        } else {
            None
        };
        if let Some((code, consumed)) = merged {
            out.push_str(&code);
            idx += consumed;
        } else {
            match stmt::translate_stmt(owned[idx], ctx, scope, fields_literal) {
                Ok(code) => out.push_str(&code),
                Err(e) => {
                    ctx.tail_expr_ret.set(false);
                    return Err(e);
                }
            }
            idx += 1;
        }
    }
    ctx.tail_expr_ret.set(false);
    Ok(out)
}

/// Translate one gate-passing route file (JS source) into a full Rust handler fn,
/// using the default entry name `route`.
///
/// `rel_path` is the path relative to the JS root (e.g. "routes/51.js"),
/// used for struct naming and the handler function name.
/// `projection_struct` is the route's projection struct name (from types.rs),
/// or None if the file has no `const fields` (no load() call).
/// `schema` is the parsed GraphQL schema — used to type projection member
/// chains (Int leaves -> Option<i64>, String leaves -> Option<String>).
/// May be None (chains then default to Option<String>, M1 behaviour).
///
/// The generated function references `code`, `host`, `Route`,
/// `DAY_MS`/`HOUR_MS`/`MINUTE_MS`/`SECOND_MS`, and `types::<StructName>`.
pub fn translate_route_fn(
    rel_path: &str,
    js_source: &str,
    projection_struct: Option<&str>,
    schema: Option<&crate::schema_parser::Schema>,
) -> TranslateOutcome {
    translate_route_fn_with_entry(
        rel_path,
        js_source,
        projection_struct,
        schema,
        "route",
        None,
        None,
        None,
        None,
        None,
        false,
    )
}

/// Same as [`translate_route_fn`] but with a configurable entry function name
/// (from `[entry] route_name` in js2rust.toml).
///
/// S2: `typed` is the config's `[typed_entries]` spec for THIS route, when
/// gray-released — the destructured binding deserializes into a generated
/// struct (defined at the top of the emitted file) and the fn's error
/// channel switches to `Result<T, JsError>` (old String errors convert in
/// through `From<String>`; the dispatcher's `?` converts back out through
/// `From<JsError> for String`, so its arms stay byte-identical).
#[allow(clippy::too_many_arguments)]
pub fn translate_route_fn_with_entry(
    rel_path: &str,
    js_source: &str,
    projection_struct: Option<&str>,
    schema: Option<&crate::schema_parser::Schema>,
    route_name: &str,
    symbol_table: Option<&crate::symbol_table::SymbolTable>,
    rust_helpers: Option<&std::collections::HashMap<String, String>>,
    helper_captures: Option<&std::collections::HashMap<String, Vec<(String, env::FreeKind)>>>,
    helper_writebacks: Option<&std::collections::HashMap<String, Vec<usize>>>,
    typed: Option<&crate::config::TypedEntrySpec>,
    js_error_channel: bool,
) -> TranslateOutcome {
    // F1: the route entry shape (async fn {module}_{entry}, Route out).
    crate::rule_hits::hit("F1");
    // N28: namespace-import member calls (`SyncPub.newMsg(..)`) normalize to
    // plain calls before parsing (see normalize_namespace_member_calls).
    let normalized_source;
    let js_source = match normalize_namespace_member_calls(js_source) {
        std::borrow::Cow::Borrowed(s) => s,
        std::borrow::Cow::Owned(o) => {
            normalized_source = o;
            normalized_source.as_str()
        }
    };
    // Concise-body const arrows become block bodies so the nested-fn hoist
    // can lift them (see normalize_concise_arrow_bodies).
    let concise_arrow_source;
    let js_source = match normalize_concise_arrow_bodies(js_source, rel_path) {
        std::borrow::Cow::Borrowed(s) => s,
        std::borrow::Cow::Owned(o) => {
            concise_arrow_source = o;
            concise_arrow_source.as_str()
        }
    };
    let allocator = Allocator::default();
    let source_type = SourceType::from_path(rel_path).unwrap_or_default();

    let ret = Parser::new(&allocator, js_source, source_type).parse();
    if !ret.diagnostics.is_empty() {
        let first = ret
            .diagnostics
            .first()
            .map(|d| d.to_string())
            .unwrap_or_default();
        return TranslateOutcome::Failed(TranslateError::ParseFailed(first));
    }

    let program = ret.program;
    match stmt::translate_program(stmt::ProgramInput {
        rel_path,
        program: &program,
        source: js_source,
        projection_struct,
        schema,
        entry_name: route_name,
        symbol_table,
        rust_helpers,
        helper_captures,
        helper_writebacks,
        is_func: false,
        typed_entry: typed,
        js_error_channel,
    }) {
        Ok(body) => {
            // Entry naming (decision 5): `{module}_{js_entry_fn}` when the
            // symbol table is present; v1 `handler_{struct}` fallback for
            // single-file mode.
            let fn_name = symbol_table
                .map(|st| st.entry_unique_name(rel_path, route_name))
                .unwrap_or_else(|| handler_fn_name(rel_path));
            let mut out = String::new();
            out.push_str(&format!(
                "/// Auto-translated from {}.\n",
                rel_path.replace('\\', "/")
            ));
            // S2: the gray-released typed binding's struct lives at the top
            // of this file (an inference shape, not a GraphQL projection —
            // it never lands in gen/types.rs). Fields are the spec's table;
            // entry-JSON keys are always optional (a missing key reads
            // None, matching the old `w(..)` null semantics).
            if let Some(spec) = typed {
                let fields: Vec<String> = spec
                    .fields
                    .iter()
                    .map(|(js, ty)| {
                        let rust_field = crate::rust_translator::expr::rust_ident(js);
                        format!("    pub {rust_field}: {ty},\n")
                    })
                    .collect();
                out.push_str(&format!(
                    "#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]\npub struct {ident} {{\n{fields}}}\n\n",
                    ident = spec.ident,
                    fields = fields.join(""),
                ));
            }
            // The plumbing params (`code`, `host`) are only spelled when the
            // body actually references them. A route whose body never
            // touches one binds `_code` / `_host` (rustc
            // unused_variables); the dispatcher calls by position, so the
            // rename is call-compatible. The text scan is conservative: a
            // string literal containing the word reads as "used" (safe
            // direction) — a false "unused" is impossible because every
            // reference spells the identifier in code position.
            let code_param = if body_uses_word(&body, "code") {
                "code"
            } else {
                "_code"
            };
            let host_param = if body_uses_word(&body, "host") {
                "host"
            } else {
                "_host"
            };
            // S2/M3: the error channel is JsError when EITHER the typed spec
            // is attached (S2 gray-release, per-entry) or the M3 emission
            // switch is on (whole-corpus). A legacy String error converts in
            // through `From<String>` at every `?`, so the body text is
            // otherwise identical.
            let err_ty = if typed.is_some() || js_error_channel {
                "JsError"
            } else {
                "String"
            };
            out.push_str(&format!(
                "async fn {}({}: &str, _extra: &str, {}: &dyn Host) -> Result<{}, {}> {{\n",
                fn_name,
                code_param,
                host_param,
                crate::host_table::route_struct_name(),
                err_ty,
            ));
            out.push_str(&body);
            out.push_str("}\n");
            TranslateOutcome::Translated(out)
        }
        Err(e) => TranslateOutcome::Failed(e),
    }
}

/// Translate ONE **func/** file (entry `main(req)`) into a full Rust handler
/// fn with the func signature
/// `async fn handler_<name>(req: &str, host: &dyn Host) -> Result<serde_json::Value, String>`.
///
/// Differs from [`translate_route_fn_with_entry`] in three ways:
/// - the entry fn is looked up by `func_name` (default `main`), not `route`;
/// - the single JS param (`req` / `ctx`) binds as a `serde_json::Value`
///   parsed from the handler's `req: &str` argument;
/// - any `return <v>` lowers to `Ok(v.to_json_value())` (func handlers
///   return arbitrary JSON, matching the `Host::func_script` contract).
#[allow(clippy::too_many_arguments)]
pub fn translate_func_fn(
    rel_path: &str,
    js_source: &str,
    schema: Option<&crate::schema_parser::Schema>,
    symbol_table: Option<&crate::symbol_table::SymbolTable>,
    func_name: &str,
    rust_helpers: Option<&std::collections::HashMap<String, String>>,
    helper_captures: Option<&std::collections::HashMap<String, Vec<(String, env::FreeKind)>>>,
    helper_writebacks: Option<&std::collections::HashMap<String, Vec<usize>>>,
    js_error_channel: bool,
) -> TranslateOutcome {
    // Concise-body const arrows become block bodies so the nested-fn hoist
    // can lift them (see normalize_concise_arrow_bodies).
    let concise_arrow_source;
    let js_source = match normalize_concise_arrow_bodies(js_source, rel_path) {
        std::borrow::Cow::Borrowed(s) => s,
        std::borrow::Cow::Owned(o) => {
            concise_arrow_source = o;
            concise_arrow_source.as_str()
        }
    };
    let allocator = Allocator::default();
    let source_type = SourceType::from_path(rel_path).unwrap_or_default();

    let ret = Parser::new(&allocator, js_source, source_type).parse();
    if !ret.diagnostics.is_empty() {
        let first = ret
            .diagnostics
            .first()
            .map(|d| d.to_string())
            .unwrap_or_default();
        return TranslateOutcome::Failed(TranslateError::ParseFailed(first));
    }

    let program = ret.program;
    match stmt::translate_program(stmt::ProgramInput {
        rel_path,
        program: &program,
        source: js_source,
        projection_struct: None,
        schema,
        entry_name: func_name,
        symbol_table,
        rust_helpers,
        helper_captures,
        helper_writebacks,
        is_func: true,
        typed_entry: None,
        js_error_channel,
    }) {
        Ok(body) => {
            // Entry naming (decision 5) — same rule as the route branch.
            let fn_name = symbol_table
                .map(|st| st.entry_unique_name(rel_path, func_name))
                .unwrap_or_else(|| handler_fn_name(rel_path));
            let mut out = String::new();
            out.push_str(&format!(
                "/// Auto-translated from {}.\n",
                rel_path.replace('\\', "/")
            ));
            // Same `_host` rule as the route entry above.
            let host_param = if body_uses_word(&body, "host") {
                "host"
            } else {
                "_host"
            };
            // M3: same channel rule as the route entry — config switch on
            // means JsError; legacy String bodies convert in at `?`.
            let err_ty = if js_error_channel {
                "JsError"
            } else {
                "String"
            };
            out.push_str(&format!(
                "async fn {}(req: &str, {}: &dyn Host) -> Result<serde_json::Value, {}> {{\n",
                fn_name, host_param, err_ty
            ));
            out.push_str(&body);
            out.push_str("}\n");
            TranslateOutcome::Translated(out)
        }
        Err(e) => TranslateOutcome::Failed(e),
    }
}

use oxc::parser::Parser;

/// Word-boundary check: does the translated body reference this binding?
/// Used for the entry plumbing params (`code`/`host`) and the array-op
/// callback params whose folded bodies dropped their reads: a false "used"
/// (a string literal containing the word) keeps the plain name — safe; a
/// false "unused" is impossible, since every reference spells the
/// identifier in code position.
pub(crate) fn body_uses_word(body: &str, name: &str) -> bool {
    body.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .any(|tok| tok == name)
}

/// Word-presence scan that ignores string-literal regions (plain `"..."` and
/// raw `r#"..."#` literals). A residual bind's later lines routinely hold the
/// name inside a JsonLeaf path (`&[K("route")]`, `&[K("fields")]`) — that is
/// DATA, not a binding reference, and renaming the decl to `_route` stays
/// safe. Raw bodies are skipped WHOLE (a raw body containing `"` would
/// otherwise desync the quote parity and hide later real identifiers); a
/// real identifier elsewhere counts as a use and keeps the plain name.
pub(crate) fn body_uses_word_code(body: &str, name: &str) -> bool {
    let b = body.as_bytes();
    let mut i = 0;
    let n = b.len();
    let mut cur = String::new();
    while i < n {
        // Raw string: `r"..."` / `r#"..."#` / `r##"..."##`. The interior is
        // DATA (a regex/JSON template), but a raw body may itself contain
        // `"` (`r#"x " + {}"#`, the routes/164 debug lines). Treating those
        // quotes as normal string delimiters desyncs the quote parity and
        // every later identifier reads as "inside a string" — a false
        // NEGATIVE that underscored a used binding (E0425). Skip the whole
        // raw literal, closing `"` + the same number of `#`s.
        if b[i] == b'r' && cur.is_empty() {
            let mut j = i + 1;
            let mut hashes = 0usize;
            while j < n && b[j] == b'#' {
                hashes += 1;
                j += 1;
            }
            if j < n && b[j] == b'"' {
                j += 1;
                while j < n {
                    if b[j] == b'"' {
                        let mut k = j + 1;
                        let mut h = 0usize;
                        while k < n && h < hashes && b[k] == b'#' {
                            h += 1;
                            k += 1;
                        }
                        if h == hashes {
                            j = k;
                            break;
                        }
                    }
                    j += 1;
                }
                i = j;
                continue;
            }
        }
        match b[i] {
            // Double quotes only. Single quotes are Rust lifetime/label
            // tokens (`'__loop_0`, `'static`) — not strings — and the
            // generated code has no char literals, so treating `'` as a
            // string opener would skip to the end of line and swallow a
            // real identifier after a label.
            b'"' => {
                i += 1;
                while i < n && b[i] != b'"' {
                    if b[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
                i += 1; // past the closing quote
            }
            c if c.is_ascii_alphanumeric() || c == b'_' => {
                cur.push(c as char);
                i += 1;
            }
            _ => {
                if cur == name {
                    return true;
                }
                cur.clear();
                i += 1;
            }
        }
    }
    cur == name
}

/// P6 — translator residual-bind underscore pass (2026-11-08, the
/// 《翻译器遗留问题》 batch — now archived, zero residual items;
/// the corpus project's docs/archive notes).
///
/// A residual bind: the JS variable IS used in the fn body, but every use
/// consumed the keep/inline/fold path — the JsonLeaf machinery re-reads the
/// kept Value chain for truthiness/member/argument uses (`!cardNum`,
/// `intent_order.errMsg`), `Math.max` re-evaluates its arguments, a
/// passthrough marshals the raw `_extra` — so the generated binding is
/// never referenced and rustc flags it `unused_variables`. The binding's
/// initializer is a pure query the use sites already re-derive, so an
/// underscored name preserves bit-for-bit behavior while clearing the
/// translator-form warning.
///
/// BOTH gates must hold before a rename:
/// 1. the binding name never appears in the fn text after its own line (the
///    same conservative word scan as `_host`/`_args`: a later shadow
///    declaration or a string-literal hit reads as used — safe);
/// 2. the JS identifier has at least one real USE in the fn body AST — an
///    `IdentifierReference` (binding identifiers, property keys and member
///    names don't count). A JS-dead variable fails gate 2, keeps its plain
///    name and stays the upstream mirror signal (D 类); a binding the
///    assignment translations reference fails gate 1 (B 类 mirror intact).
///
/// Type filters (inventory of the 59 audited residuals + 2026-11-09):
/// `Option<String>` (the JsonLeaf / chain-leaf shape, 51 cases),
/// `serde_json::Value` (helper-call results / route-param decodes, 5),
/// `bool` (folded member reads, 1) and `String` (regex-match string
/// extracts, routes/118 `r#match` ×6). `r#` raw names cannot take a `_`
/// prefix directly — they rename to `_{bare}` (strip `r#`, so `r#match`
/// becomes `_match`); word scans split on `#`, so the later-use gate for a
/// raw name uses a literal substring search over lines with the shadowing
/// same-name `let` decls excluded (a shadow declaration is not a
/// reference).
/// N44: does the FIRST whole-word occurrence of `name` in `body` sit on the
/// left of a plain assignment? Used to decide a capture can bind bare.
pub(crate) fn first_use_is_write(body: &str, name: &str) -> bool {
    let bytes = body.as_bytes();
    let mut from = 0;
    while let Some(p) = body[from..].find(name) {
        let i = from + p;
        let before_ok = i == 0
            || !(bytes[i - 1].is_ascii_alphanumeric()
                || bytes[i - 1] == b'_'
                || bytes[i - 1] == b'#');
        let after = i + name.len();
        let after_ok =
            after >= bytes.len() || !(bytes[after].is_ascii_alphanumeric() || bytes[after] == b'_');
        if before_ok && after_ok {
            let rest = body[after..].trim_start();
            return rest.starts_with('=') && !rest.starts_with("==");
        }
        from = after;
    }
    false
}

pub(crate) fn underscore_residual_binds(
    code: &mut String,
    fn_decl: &oxc::ast::ast::Function<'_>,
    ctx: &RouteCtx,
) {
    underscore_residual_binds_in(fn_decl.body.as_deref(), code, ctx);
}

/// [`underscore_residual_binds`] over a bare body (the nested-fn path has
/// only a `FnShape` — no `Function` handle).
pub(crate) fn underscore_residual_binds_in(
    body: Option<&oxc::ast::ast::FunctionBody<'_>>,
    code: &mut String,
    ctx: &RouteCtx,
) {
    use std::collections::HashSet;

    // Gate 2: JS uses of the fn body (IdentifierReference occurrences). A
    // residual bind's JS variable IS read (the read re-walks the keep chain
    // in the emitted Rust), so it counts as a JS use and the binding is
    // underscored; a JS-dead var (D 类 manifest) has no JS use and keeps its
    // plain name as the upstream mirror signal.
    //
    // Scope-aware resolution is deliberately NOT attempted: a residual's
    // declaration and its reads usually share the SAME lexical block (e.g.
    // routes/130 `const intent_order` + `if (intent_order.errMsg)` both in
    // the `if (orderProductName…)` body), so treating a nested block-local
    // declaration as a shadow would wrongly hide the reads (2026-11-08
    // regression probe — reverted).
    #[derive(Default)]
    struct UseScan {
        used: HashSet<String>,
    }
    impl<'a> oxc::ast_visit::Visit<'a> for UseScan {
        fn visit_identifier_reference(&mut self, it: &oxc::ast::ast::IdentifierReference<'a>) {
            self.used.insert(it.name.as_str().to_string());
        }
    }
    let mut scan = UseScan::default();
    if let Some(b) = body {
        for st in &b.statements {
            scan.visit_statement(st);
        }
    }
    let used_rust: HashSet<String> = scan.used.iter().map(|n| ctx.rust_name(n)).collect();

    let lines: Vec<&str> = code.split('\n').collect();
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    for (i, line) in lines.iter().enumerate() {
        if let Some(name) = residual_binding_name(line) {
            // N43: an UNTYPED block binding (`let sorted = {`) carries its own
            // lowering body in the following lines — the inner `sorted`
            // references there are not later reads of the binding, so the
            // later-use scan must start AFTER the closing `};`.
            let untyped_block = {
                let t = line.trim_start();
                t.strip_prefix("let ")
                    .map(|r| {
                        let r = r.strip_prefix("mut ").unwrap_or(r);
                        !r.contains(':') && r.contains("= {")
                    })
                    .unwrap_or(false)
            };
            let block_end = if untyped_block {
                let mut depth: i32 = 0;
                let mut end = i;
                for (j, l) in lines[i..].iter().enumerate() {
                    depth += l.matches('{').count() as i32;
                    depth -= l.matches('}').count() as i32;
                    if depth <= 0 && j > 0 {
                        end = i + j;
                        break;
                    }
                }
                Some(end)
            } else {
                None
            };
            // Gate 1 rest — the binding's own RHS on the same line PLUS every
            // later line. The same-line RHS is needed because a `.then(resp =>
            // { .. })` block lowers to `parts.join(" ")` and the statement
            // emitter strips its root braces, so `let resp: Value = <call>;
            // debug(&resp)` sit on ONE line — `lines[i+1..]` alone would miss
            // the reference (routes/43 E0425).
            let same_line_rest = if block_end.is_some() {
                ""
            } else {
                line.split_once('=').map(|(_, r)| r.trim()).unwrap_or("")
            };
            let after_idx = block_end.map(|e| e + 1).unwrap_or(i + 1);

            // r# raw names rename to `_{bare}` — `r#match` → `_match`
            let bare = name.strip_prefix("r#").unwrap_or(name.as_str());
            // Later-use gate for a raw name: word scans split on `#`, so a
            // literal substring search is used instead; a later SAME-NAME
            // `let` line is a fresh shadow decl (a new binding per loop
            // iteration), not a reference, so exactly those lines are
            // excluded — a different binding's decl line that merely
            // references this name still counts as a use.
            let rest_no_shadow_decls = std::iter::once(same_line_rest.to_string())
                .chain(lines[i + 1..].iter().filter_map(|l| {
                    let t = l.trim_start();
                    let mut r = t.strip_prefix("let ");
                    if r.is_none() {
                        r = None;
                    }
                    let after_let = match r {
                        Some(rest) => rest.strip_prefix("mut ").unwrap_or(rest).trim_start(),
                        None => t, // not a decl line — keep it
                    };
                    let is_same_name_decl = after_let.starts_with(&format!("{name}:"));
                    if is_same_name_decl {
                        None
                    } else {
                        Some((*l).to_string())
                    }
                }))
                .collect::<Vec<_>>()
                .join("\n");
            // N47 表现一：普通名字的同名 `let` 声明行是「新绑定」而非引用
            // （兄弟分支 / 后续块的同名重复声明——routes/6154c 的首个
            // `let reason: Option<String>` 曾被第二个分支的同名声明行挡住，
            // 无法像第二个那样被 P6 下划线化）。与 r# 名字的
            // `rest_no_shadow_decls` 同理剔除声明行，但保守保留其 RHS 参与
            // 扫描——`let x: T = x.something()` 形态的自引用仍算使用。
            let rest_plain_no_shadow = {
                let mut parts: Vec<String> = vec![same_line_rest.to_string()];
                let same_name_head = format!("{name}:");
                for l in lines[after_idx.min(lines.len())..].iter() {
                    let t = l.trim_start();
                    let after_let = t
                        .strip_prefix("let ")
                        .map(|r| r.strip_prefix("mut ").unwrap_or(r).trim_start());
                    let same_name_decl = after_let.map(|a| a.starts_with(&same_name_head));
                    if same_name_decl.unwrap_or(false) {
                        // 保留 RHS：两行声明的 RHS 在下一行自然保留；单行
                        // 声明的 RHS（可能自引用旧绑定）也参与扫描。
                        parts.push(
                            l.split_once('=')
                                .map(|(_, rhs)| rhs.to_string())
                                .unwrap_or_default(),
                        );
                    } else {
                        parts.push((*l).to_string());
                    }
                }
                parts.join("\n")
            };
            let later_use = if name.starts_with("r#") {
                rest_no_shadow_decls.contains(name.as_str())
            } else {
                body_uses_word_code(&rest_plain_no_shadow, &name)
            };

            if used_rust.contains(&name)
                // Collision gate: `_{bare}` is already a token somewhere in
                // the fn — renaming to `_x` would shadow an existing raw
                // `_extra: &str` param / a call site spelling it (E0308,
                // routes/37, routes/41). Scan the ORIGINAL `code`: duplicate
                // dead bindings of the same name still both rename (the first
                // rename isn't visible to the scan — harmless shadowing).
                && !body_uses_word(code.as_str(), &format!("_{bare}"))
                && i + 1 < lines.len()
                // String-aware: the name inside a JsonLeaf path
                // (`&[K("route")]`) is data, not a reference — only a real
                // identifier after the decl blocks the rename.
                && !later_use
            {
                // The decl name sits before the type on the binding line, so
                // the first `{name}:` hit is the declaration itself. An
                // untyped block binding has no type — rename after `let `.
                let renamed = if untyped_block {
                    line.replacen(&format!("let {name} "), &format!("let _{bare} "), 1)
                } else {
                    line.replacen(&format!("{name}:"), &format!("_{bare}:"), 1)
                };
                out.push(renamed);
                continue;
            }
        }
        out.push((*line).to_string());
    }
    *code = out.join("\n");
}

/// The binding name of a `let` line whose type is one of the residual-prone
/// shapes (see [`underscore_residual_binds`]); `None` for every other line.
fn residual_binding_name(line: &str) -> Option<String> {
    let t = line.trim_start();
    let rest = t.strip_prefix("let ")?;
    let rest = rest.strip_prefix("mut ").unwrap_or(rest);
    // Untyped block binding: `let sorted = { .. };` — the sort write-back
    // path (routes/11) returns the sorted vec into the binding, but every
    // JS read re-queries the source field, leaving a dead binding. Only the
    // `= {` shape is considered (a plain `let x = expr;` never comes from a
    // multi-statement lowering).
    let (head, rhs) = match rest.split_once('=') {
        Some((h, r)) => (h.trim(), r.trim_start()),
        None => ("", ""),
    };
    if !head.is_empty() && !head.contains(':') && rhs.starts_with('{') {
        let bare = head.strip_prefix("r#").unwrap_or(head);
        let mut cs = bare.chars();
        match cs.next() {
            Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
            _ => return None,
        }
        if cs.all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Some(head.to_string());
        }
    }
    let (name, after) = rest.split_once(':')?;
    let name = name.trim();
    let bare = name.strip_prefix("r#").unwrap_or(name);
    let mut cs = bare.chars();
    match cs.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return None,
    }
    if !cs.all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    let after = after.trim_start();
    for ty in ["Option<String>", "serde_json::Value", "bool", "String"] {
        if let Some(a2) = after.strip_prefix(ty) {
            if a2.trim_start().starts_with('=') {
                return Some(name.to_string());
            }
        }
    }
    None
}

/// Handler function name for a route file path.
/// "routes/51.js" -> "handler_route51"
///
/// v1 legacy naming — only used as the fallback when no symbol table is
/// available (single-file mode / unit tests). The pipeline and both
/// translators resolve entry names through
/// `SymbolTable::entry_unique_name` (`{module}_{js_entry_fn}`).
pub fn handler_fn_name(rel_path: &str) -> String {
    let struct_name = crate::projection::sanitize_struct_name(rel_path);
    format!("handler_{}", struct_name.to_lowercase())
}

/// Cross-fn capture scan (batch 10): a helper's free identifiers are JS
/// closure captures of the ENTRY fn's scope (17.js `getCrmStaffId` uses the
/// route param `code`). Rust fns cannot capture, so the pipeline passes each
/// capture as a trailing `args` element (same contract as the nested-fn
/// hoist); this scan is the pipeline's pass-A probe that decides the capture
/// set BEFORE the real translation runs.
pub struct HelperCaptureScan {
    /// Direct free identifiers of the helper, lexicographically sorted —
    /// these are entry-scope captures.
    pub direct: Vec<String>,
    /// Names bound inside the helper (params + locals; nested fn interiors
    /// excluded — they are their own translation units). Forwarded captures
    /// from callees must not collide with these.
    pub bound: std::collections::HashSet<String>,
    /// Marshalling kind per direct capture, inferred from the helper's own
    /// use-shape (`free_kind_for`), so definition and call sites agree.
    pub kinds: std::collections::HashMap<String, env::FreeKind>,
}

/// Parse `js_source`, locate helper `helper_js_name`, and scan it for
/// entry-scope captures. Fails on parse errors or a missing fn declaration.
pub fn helper_capture_scan(
    rel_path: &str,
    js_source: &str,
    helper_js_name: &str,
    symbol_table: Option<&crate::symbol_table::SymbolTable>,
) -> Result<HelperCaptureScan, TranslateError> {
    use oxc::ast::ast::{Declaration, Statement};

    // N27: materialize const-arrow helpers the same way translate_helper_fn
    // does, so the free-ident scan targets the equivalent Function node.
    let normalized = normalize_const_arrow_source(js_source, rel_path, helper_js_name);
    let js_source: &str = normalized.as_deref().unwrap_or(js_source);

    let allocator = Allocator::default();
    let source_type = SourceType::from_path(rel_path).unwrap_or_default();
    let ret = Parser::new(&allocator, js_source, source_type).parse();
    if !ret.diagnostics.is_empty() {
        let first = ret
            .diagnostics
            .first()
            .map(|d| d.to_string())
            .unwrap_or_default();
        return Err(TranslateError::ParseFailed(first));
    }
    let program = ret.program;
    let mut target: Option<&Function<'_>> = None;
    for stmt in program.body.iter() {
        let fd: Option<&Function<'_>> = match stmt {
            Statement::FunctionDeclaration(fd) => Some(fd),
            Statement::ExportDeclaration(exp) => match &exp.declaration {
                Declaration::FunctionDeclaration(fd) => Some(fd),
                _ => None,
            },
            _ => None,
        };
        if let Some(fd) = fd {
            if fd
                .id
                .as_ref()
                .map(|i| i.name.as_str() == helper_js_name)
                .unwrap_or(false)
            {
                target = Some(fd);
                break;
            }
        }
    }
    let Some(fn_decl) = target else {
        return Err(TranslateError::NoRouteFunction(format!(
            "helper `{}` not found in {}",
            helper_js_name, rel_path
        )));
    };

    let mut ctx = RouteCtx::new(rel_path, js_source, None);
    ctx.in_helper.set(true);
    stmt::populate_lookups(&mut ctx, rel_path, symbol_table);
    // N38: JS default parameter values of this file's helpers (a call site
    // that omits trailing args passes the default, not JSON null).
    *ctx.helper_defaults.borrow_mut() = stmt::scan_fn_defaults(&program);
    // N19: register the file's thunk COMBINATORS so a call site inside this
    // helper folds the call into an `if` / `map` block (routes/54.js
    // `copyPhoneRealName` calls `tempFuncIf`).
    for (name, kind) in nested_fn::scan_thunk_combinators(&program) {
        ctx.thunk_combinators.borrow_mut().insert(name, kind);
    }
    // N23c: register the file's error classes (`class X extends Error`) —
    // `throw new X(..)` inside a helper body encodes the tagged JSON and
    // `e instanceof X` checks the tag (create_order afterHistoryVerify).
    ctx.error_classes = stmt::scan_error_classes(&program);

    let (direct, bound) = unresolved_free_idents(fn_decl, &ctx);
    let kinds = direct
        .iter()
        .map(|n| {
            (
                n.clone(),
                nested_fn::free_kind_for(nested_fn::FnShape::of(fn_decl), n, js_source),
            )
        })
        .collect();
    Ok(HelperCaptureScan {
        direct,
        bound,
        kinds,
    })
}

/// Batch3 write-through pre-scan over one top-level helper: the JS param
/// indexes whose object contents the helper mutates through a member write
/// (no plain re-assignment of the same param — a rebinding never reaches the
/// caller) AND whose use-shape is Json. The pipeline collects these into
/// `ctx.helper_writebacks` (unique_name -> indexes); a call site whose callee
/// appears there unwraps the helper's `[js_ret, wb0, wb1, ..]` return array
/// and assigns the slots back (JS reference semantics on `args.pop()` clones).
///
/// Must agree with the in-translator scan (`scan_param_writeback` +
/// [`infer_param_kind`]) — the helper emitter mounts its suffix from the same
/// inputs, so both sides see the same set.
pub fn helper_writeback_scan(
    rel_path: &str,
    js_source: &str,
    helper_js_name: &str,
) -> Option<Vec<usize>> {
    use oxc::ast::ast::{Declaration, Statement};

    let normalized = normalize_const_arrow_source(js_source, rel_path, helper_js_name);
    let js_source: &str = normalized.as_deref().unwrap_or(js_source);
    let allocator = Allocator::default();
    let source_type = SourceType::from_path(rel_path).unwrap_or_default();
    let ret = Parser::new(&allocator, js_source, source_type).parse();
    if !ret.diagnostics.is_empty() {
        return None;
    }
    let program = ret.program;
    let mut target: Option<&Function<'_>> = None;
    for stmt in program.body.iter() {
        let fd: Option<&Function<'_>> = match stmt {
            Statement::FunctionDeclaration(fd) => Some(fd),
            Statement::ExportDeclaration(exp) => match &exp.declaration {
                Declaration::FunctionDeclaration(fd) => Some(fd),
                _ => None,
            },
            _ => None,
        };
        if let Some(fd) = fd {
            if fd
                .id
                .as_ref()
                .map(|i| i.name.as_str() == helper_js_name)
                .unwrap_or(false)
            {
                target = Some(fd);
                break;
            }
        }
    }
    let fn_decl = target?;
    let fn_body = fn_decl.body.as_deref()?;
    let body_text = &js_source[fn_body.span.start as usize..fn_body.span.end as usize];
    let (plain, member) = stmt::scan_param_writeback(&fn_decl.params, Some(fn_body));
    // N48-2c chain conduction (static twin of the mod.rs translation-time
    // rule): a param a DIRECT nested fn mutates through ITS CAPTURE of the
    // same name (alias write or direct member write inside the nested
    // body) rides the same write-back contract — the call site's capture
    // write-back assigns into the param. Static approximations of the
    // capture set: the OUTER param names classified inside the nested body
    // (a nested `function` declaration is a tier boundary; deeper tiers
    // forward through the same names).
    let mut nested_hits: std::collections::HashSet<String> = std::collections::HashSet::new();
    for s in &fn_body.statements {
        if let Statement::FunctionDeclaration(nested) = s {
            if let Some(nb) = nested.body.as_deref() {
                let names: Vec<String> = fn_decl
                    .params
                    .items
                    .iter()
                    .filter_map(|p| p.pattern.get_identifier_name())
                    .map(|n| n.to_string())
                    .collect();
                let (n_plain, n_member) = stmt::scan_names_writeback(&names, Some(nb));
                for n in &names {
                    if n_member.contains(n) && !n_plain.contains(n) {
                        nested_hits.insert(n.clone());
                    }
                }
                let (alias_pairs, _) = stmt::scan_alias_write_pairs(&nb.statements);
                for (_alias, src) in alias_pairs {
                    if !n_plain.contains(&src) {
                        nested_hits.insert(src);
                    }
                }
            }
        }
    }
    let mut out = Vec::new();
    for (i, p) in fn_decl.params.items.iter().enumerate() {
        let Some(name) = p.pattern.get_identifier_name() else {
            continue;
        };
        let name = name.to_string();
        if plain.contains(&name) {
            continue;
        }
        let member_hit = member.contains(&name) || nested_hits.contains(&name);
        if !member_hit {
            continue;
        }
        if matches!(infer_param_kind(&name, body_text), ParamKind::Json) {
            out.push(i);
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Free-identifier scanner: collects bound names (params/locals), identifier
/// callees, and free identifier references. Nested `function` declarations
/// are HOISTED as sibling fns (see `nested_fn`), so both their names (as
/// callees) and their interiors are kept out of `free`.
struct FreeIdentScan {
    bound: std::collections::HashSet<String>,
    callees: std::collections::HashSet<String>,
    free: std::collections::HashSet<String>,
}

impl<'a> oxc::ast_visit::Visit<'a> for FreeIdentScan {
    fn visit_identifier_reference(&mut self, it: &oxc::ast::ast::IdentifierReference<'a>) {
        let n = it.name.to_string();
        if !self.bound.contains(&n) && !crate::rust_translator::expr::is_js_builtin_object(&n) {
            self.free.insert(n);
        }
    }
    fn visit_binding_identifier(&mut self, it: &oxc::ast::ast::BindingIdentifier<'a>) {
        self.bound.insert(it.name.to_string());
    }
    fn visit_call_expression(&mut self, it: &oxc::ast::ast::CallExpression<'a>) {
        if let oxc::ast::ast::Expression::Identifier(id) = &it.callee {
            self.callees.insert(id.name.to_string());
        }
        oxc::ast_visit::walk::walk_call_expression(self, it);
    }
    fn visit_statement(&mut self, it: &oxc::ast::ast::Statement<'a>) {
        if let oxc::ast::ast::Statement::FunctionDeclaration(fd) = it {
            if let Some(id) = &fd.id {
                self.callees.insert(id.name.to_string());
            }
            return;
        }
        oxc::ast_visit::walk::walk_statement(self, it);
    }
}

/// Run the free-identifier scan on `fn_decl` and return the resolved-free
/// set (sorted) plus the bound set. "Resolved-free" excludes identifier
/// callees, file consts (via `ctx.const_lookup`), and the project's
/// `[[constants.time]]` names (which resolve at expression time as numeric
/// literals — a helper doing `now - 24 * HOUR_MS` is NOT capturing entry
/// scope).
pub(crate) fn unresolved_free_idents(
    fn_decl: &Function<'_>,
    ctx: &RouteCtx,
) -> (Vec<String>, std::collections::HashSet<String>) {
    let mut fscan = FreeIdentScan {
        bound: std::collections::HashSet::new(),
        callees: std::collections::HashSet::new(),
        free: std::collections::HashSet::new(),
    };
    fscan.visit_function(fn_decl, oxc::syntax::scope::ScopeFlags::empty());
    let lookup_keys: std::collections::HashSet<String> =
        ctx.const_lookup.keys().map(|k| k.to_string()).collect();
    let mut unresolved: Vec<String> = fscan
        .free
        .iter()
        .filter(|n| {
            !fscan.callees.contains(n.as_str())
                && !lookup_keys.contains(n.as_str())
                && crate::runtime_globals::time_ms(n).is_none()
                // Injected runtime globals (`isPreview`, ...) lower to a fixed
                // Rust expression in place; they are not enclosing locals and
                // must not be captured (`Dynamic::from(isPreview.to_string())`
                // names a binding that does not exist).
                && !crate::runtime_globals::is_global(n)
                // N20: a `[template_builder]` ctor name (`new TemplateFunc()`
                // in a LIB fn body — removePhoneReal, realname.js) is a
                // compile-time-expansion constructor, not a free local. The
                // helper path never saw this shape (entries bind it through
                // `template_vars`), so the lib free-ident gate flagged it.
                && !crate::template_builder::active()
                    .map(|b| b.is_ctor(n))
                    .unwrap_or(false)
                // N23c: an error-class name (`new OrderHistoryError(..)`)
                // is registered in `ctx.error_classes` and lowers to the
                // tagged-JSON encoding in place — not an enclosing local.
                && !ctx.error_classes.contains_key(n.as_str())
        })
        .cloned()
        .collect();
    unresolved.sort_unstable();
    (unresolved, fscan.bound)
}

/// N27: materialize a top-level `const NAME = (...) => body` (or its
/// exported spelling) as an equivalent `(async) function NAME(...) {...}`
/// declaration, so the helper paths — which target `Function` nodes — can
/// process const-arrow helpers (func/create_workbench531.js
/// `getBizHallDql`). Returns a standalone source holding just that
/// declaration (all spans inside it stay consistent for the caller's
/// span-based extraction); `None` when NAME is not a top-level const arrow
/// or the file does not parse.
/// N28: namespace-import member calls — `import * as SyncPub from "SyncPub"`
/// followed by `SyncPub.newMsg(log)` (routes/数据修复.js). The namespace
/// alias carries no runtime value; rewrite `Alias.member(` to `member(` so
/// the call dispatches through the plain-identifier path (route
/// constructors, call mappings, native fns). Purely textual and applied
/// BEFORE parsing, so every span stays consistent with `ctx.source`.
pub(crate) fn normalize_namespace_member_calls(source: &str) -> std::borrow::Cow<'_, str> {
    let mut aliases: Vec<&str> = Vec::new();
    for line in source.lines() {
        let t = line.trim_start();
        if let Some(rest) = t.strip_prefix("import * as ") {
            if let Some(alias) = rest.split_whitespace().next() {
                aliases.push(alias);
            }
        }
    }
    if aliases.is_empty() {
        return std::borrow::Cow::Borrowed(source);
    }
    let bytes = source.as_bytes();
    let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'$';
    let mut out = String::with_capacity(source.len());
    let mut i = 0usize;
    'scan: while i < source.len() {
        for &a in &aliases {
            let ab = a.as_bytes();
            if source[i..].starts_with(a)
                && (i == 0 || !is_ident(bytes[i - 1]))
                && i + ab.len() < bytes.len()
                && bytes[i + ab.len()] == b'.'
            {
                // `<alias>.<ident>(` rewrites; any other use of the alias
                // (the import line itself, a bare reference) stays as-is and
                // surfaces at its own translation site.
                let mut j = i + ab.len() + 1;
                let ident_start = j;
                while j < source.len() && is_ident(bytes[j]) {
                    j += 1;
                }
                if j == ident_start {
                    continue;
                }
                let mut k = j;
                while k < source.len() && (bytes[k] as char).is_whitespace() {
                    k += 1;
                }
                if k < source.len() && bytes[k] == b'(' {
                    out.push_str(&source[ident_start..j]);
                    i = j;
                    continue 'scan;
                }
            }
        }
        let ch = source[i..].chars().next().expect("index < len");
        out.push(ch);
        i += ch.len_utf8();
    }
    std::borrow::Cow::Owned(out)
}

fn normalize_const_arrow_source(
    js_source: &str,
    rel_path: &str,
    helper_js_name: &str,
) -> Option<String> {
    use oxc::ast::ast::{
        BindingPattern, Declaration, Expression, Statement, VariableDeclarationKind,
    };
    let allocator = Allocator::default();
    let source_type = SourceType::from_path(rel_path).unwrap_or_default();
    let ret = Parser::new(&allocator, js_source, source_type).parse();
    if ret.fatal_error || !ret.diagnostics.is_empty() {
        return None; // let the caller's own parse report the diagnostics
    }
    let mut found: Option<(&oxc::ast::ast::ArrowFunctionExpression<'_>, bool)> = None;
    for stmt in &ret.program.body {
        let vd = match stmt {
            Statement::VariableDeclaration(vd) => vd,
            Statement::ExportDeclaration(exp) => match &exp.declaration {
                Declaration::VariableDeclaration(vd) => vd,
                _ => continue,
            },
            _ => continue,
        };
        if !matches!(vd.kind, VariableDeclarationKind::Const) {
            continue;
        }
        for d in &vd.declarations {
            let BindingPattern::BindingIdentifier(id) = &d.id else {
                continue;
            };
            if id.name.as_str() != helper_js_name {
                continue;
            }
            if let Some(arrow) = d.init.as_ref().and_then(|e| match e {
                Expression::ArrowFunctionExpression(a) => Some(&**a),
                _ => None,
            }) {
                found = Some((arrow, matches!(stmt, Statement::ExportDeclaration(_))));
            }
        }
    }
    let (arrow, _is_export) = found?;
    // NB: for arrows oxc's FormalParameters span includes the surrounding
    // parens — strip them (an arrow may also be paren-less: `x => ...`).
    let mut params_text = js_source
        [arrow.params.span.start as usize..arrow.params.span.end as usize]
        .trim()
        .to_string();
    if params_text.starts_with('(') && params_text.ends_with(')') {
        params_text = params_text[1..params_text.len() - 1].trim().to_string();
    }
    let head = if arrow.r#async {
        "async function"
    } else {
        "function"
    };
    if let Some(body) = arrow.get_function_body() {
        let body_text = &js_source[body.span.start as usize..body.span.end as usize];
        Some(format!(
            "{head} {helper_js_name}({params_text}) {body_text}"
        ))
    } else {
        // Concise body `(...) => expr` -> `{ return expr; }`. The
        // expression text is copied verbatim (a leading `({` object
        // literal keeps its parens), so any spelling re-parses.
        let expr = arrow.get_expression()?;
        let expr_text = &js_source[expr.span().start as usize..expr.span().end as usize];
        Some(format!(
            "{head} {helper_js_name}({params_text}) {{ return {expr_text}; }}"
        ))
    }
}

/// Rewrite concise-body arrows bound by a variable declaration into BLOCK
/// bodies before parsing: `const f = (a) => expr` becomes
/// `const f = (a) => { return expr; }`.
///
/// `nested_fn::NestedDeclCollector` only recognizes the block spelling of a
/// local function, and `translate_expr` has no value form for an arrow, so a
/// concise spelling inside a function body would fail the whole file as
/// `expr_arrow_function` (routes/164.js `const pickFileInputs = (keyword)
/// => fileList.filter(..).map(..)`). The rewrite is purely textual: edit
/// points are the expression span's edges, applied in descending offset
/// order so every earlier span stays valid. Only declaration initializers
/// are touched — arrows in call arguments (`.filter(x => ..)`) keep their
/// contextual lowering.
pub(crate) fn normalize_concise_arrow_bodies<'a>(
    js_source: &'a str,
    rel_path: &str,
) -> std::borrow::Cow<'a, str> {
    use oxc::ast_visit::walk;

    #[derive(Default)]
    struct Collector {
        inserts: Vec<(u32, &'static str)>,
    }
    impl<'a> Visit<'a> for Collector {
        fn visit_variable_declaration(&mut self, it: &oxc::ast::ast::VariableDeclaration<'a>) {
            for d in &it.declarations {
                let Some(oxc::ast::ast::Expression::ArrowFunctionExpression(arrow)) =
                    d.init.as_ref()
                else {
                    continue;
                };
                let Some(expr) = arrow.get_expression() else {
                    continue;
                };
                let span = expr.span();
                self.inserts.push((span.start, "{ return "));
                self.inserts.push((span.end, "; }"));
            }
            walk::walk_variable_declaration(self, it);
        }
    }

    let allocator = Allocator::default();
    let source_type = SourceType::from_path(rel_path).unwrap_or_default();
    let ret = Parser::new(&allocator, js_source, source_type).parse();
    if ret.fatal_error || !ret.diagnostics.is_empty() {
        // Let the caller's own parse report the diagnostics.
        return std::borrow::Cow::Borrowed(js_source);
    }
    let mut c = Collector::default();
    c.visit_program(&ret.program);
    if c.inserts.is_empty() {
        return std::borrow::Cow::Borrowed(js_source);
    }
    c.inserts.sort_unstable_by_key(|x| std::cmp::Reverse(x.0));
    let mut out = js_source.to_string();
    for (at, text) in c.inserts {
        out.insert_str(at as usize, text);
    }
    std::borrow::Cow::Owned(out)
}

/// P5a: translate ONE non-entry function (a local helper) to a same-tier
/// Rust helper with the unified signature
/// `fn helper_<unique_name>(host, args_json) -> Result<Value, String>`.
///
/// Args arrive as a JSON array; each param is bound per its use-shape
/// inferred from the function body text:
///   - member access (`name.`/`name?.`/`name[`)  -> JsonValue
///   - arithmetic/comparison (`name >`, `+ name`) -> Num
///   - otherwise                                -> Str
///
/// Call sites inside Rust-tier entry code emit a direct same-tier call
/// (see `translate_await_expr`'s `rust_fn` branch), bypassing the by-name
/// `host.run_fn_dyn` marshal. A helper that fails to translate has no Rust
/// form, so any entry that transitively needs it is demoted out of the Rust
/// tier by the helper gate.
///
/// Batch 10 (cross-fn captures): `extra_captures` lists the entry-scope
/// variables this helper closes over (pipeline fixed point
/// `captures(H) = direct(H) ∪ ⋃ captures(callee) − bound(H)`). They ride
/// LAST in `args` (after the JS params) and are popped first.
/// `captures_table` carries every helper's capture list so call sites inside
/// this helper's body can append the CALLEE's captures with the callee's
/// marshalling kinds.
#[allow(clippy::too_many_arguments)]
pub fn translate_helper_fn(
    rel_path: &str,
    js_source: &str,
    schema: Option<&crate::schema_parser::Schema>,
    symbol_table: Option<&crate::symbol_table::SymbolTable>,
    helper_js_name: &str,
    extra_captures: &[(String, env::FreeKind)],
    captures_table: Option<&std::collections::HashMap<String, Vec<(String, env::FreeKind)>>>,
    js_error_channel: bool,
) -> TranslateOutcome {
    use oxc::ast::ast::{Declaration, Function, Statement};

    // N27: a const-arrow helper (`const X = (…) => …`) is materialized as
    // a function declaration in a standalone source first; everything
    // below (span-based body-text extraction, ctx source, nested-fn
    // planning) then works on the normalized text unchanged. For a plain
    // `function` helper this is a no-op and the original file source is
    // used, so whole-file scans (template vars, error classes, fields
    // literal) keep seeing the full module.
    let normalized = normalize_const_arrow_source(js_source, rel_path, helper_js_name);
    let js_source: &str = normalized.as_deref().unwrap_or(js_source);

    // N28: namespace-import member calls (`SyncPub.newMsg(..)`) normalize to
    // plain calls before parsing (see normalize_namespace_member_calls).
    let normalized_source;
    let js_source = match normalize_namespace_member_calls(js_source) {
        std::borrow::Cow::Borrowed(s) => s,
        std::borrow::Cow::Owned(o) => {
            normalized_source = o;
            normalized_source.as_str()
        }
    };
    // Concise-body const arrows become block bodies so the nested-fn hoist
    // can lift them (see normalize_concise_arrow_bodies).
    let concise_arrow_source;
    let js_source = match normalize_concise_arrow_bodies(js_source, rel_path) {
        std::borrow::Cow::Borrowed(s) => s,
        std::borrow::Cow::Owned(o) => {
            concise_arrow_source = o;
            concise_arrow_source.as_str()
        }
    };
    let allocator = Allocator::default();
    let source_type = SourceType::from_path(rel_path).unwrap_or_default();
    let ret = Parser::new(&allocator, js_source, source_type).parse();
    if !ret.diagnostics.is_empty() {
        let first = ret
            .diagnostics
            .first()
            .map(|d| d.to_string())
            .unwrap_or_default();
        return TranslateOutcome::Failed(TranslateError::ParseFailed(first));
    }
    let program = ret.program;
    // Find the function declaration (bare or exported) with matching name.
    let mut target: Option<&Function<'_>> = None;
    for stmt in program.body.iter() {
        let fd: Option<&Function<'_>> = match stmt {
            Statement::FunctionDeclaration(fd) => Some(fd),
            Statement::ExportDeclaration(exp) => match &exp.declaration {
                Declaration::FunctionDeclaration(fd) => Some(fd),
                _ => None,
            },
            _ => None,
        };
        if let Some(fd) = fd {
            if fd
                .id
                .as_ref()
                .map(|i| i.name.as_str() == helper_js_name)
                .unwrap_or(false)
            {
                target = Some(fd);
                break;
            }
        }
    }

    let Some(fn_decl) = target else {
        return TranslateOutcome::Failed(TranslateError::NoRouteFunction(format!(
            "helper `{}` not found in {}",
            helper_js_name, rel_path
        )));
    };
    let Some(fn_body) = fn_decl.body.as_deref() else {
        return TranslateOutcome::Failed(TranslateError::unsupported(
            "helper_body_missing",
            helper_js_name,
        ));
    };

    let js_name = fn_decl
        .id
        .as_ref()
        .map(|i| i.name.to_string())
        .unwrap_or_default();
    let unique_name = match symbol_table {
        Some(st) => {
            let module = st
                .module_of_path(rel_path)
                .unwrap_or_else(|| crate::symbol_table::module_slug(rel_path));
            st.fn_by(&module, &js_name)
                .map(|f| f.unique_name.clone())
                .unwrap_or_else(|| format!("{}_{}", module, crate::symbol_table::snake(&js_name)))
        }
        None => format!("helper_{}", crate::symbol_table::snake(&js_name)),
    };
    let rust_fn = format!("helper_{}", unique_name);

    // N23f: a helper may call `load(code, fields)` with its OWN file's
    // fields literal (routes/92稽核通过 `pushAiAuditNotice`). Derive the
    // projection struct from the same ground truth the pipeline's
    // projection_set uses — the fields text expands to a non-empty struct
    // tree — and pass it into the ctx so the load binds a typed projection
    // instead of failing with "route has no projection struct".
    let fields_literal = stmt::find_fields_literal(&program);
    let proj_struct: Option<String> = fields_literal.as_ref().and_then(|fields| {
        let schema = schema?;
        let sels = crate::projection::SelectionParser::parse(fields);
        if sels.is_empty() || crate::projection::expand_selection(&sels, "Event", schema).is_empty()
        {
            return None;
        }
        Some(crate::projection::sanitize_struct_name(rel_path))
    });

    let mut ctx = RouteCtx::new(rel_path, js_source, proj_struct.as_deref());
    if let Some(s) = schema {
        ctx = ctx.with_schema(s);
    }
    ctx.in_helper.set(true);
    // M3: same emission switch — the P5a helper signature and its hoisted
    // children follow the channel.
    ctx.js_error_channel.set(js_error_channel);
    stmt::populate_lookups(&mut ctx, rel_path, symbol_table);
    // N38: JS default parameter values of this file's helpers (a call site
    // that omits trailing args passes the default, not JSON null).
    *ctx.helper_defaults.borrow_mut() = stmt::scan_fn_defaults(&program);
    // N19: register the file's thunk COMBINATORS so a call site inside this
    // helper folds the call into an `if` / `map` block (routes/54.js
    // `copyPhoneRealName` calls `tempFuncIf`).
    for (name, kind) in nested_fn::scan_thunk_combinators(&program) {
        ctx.thunk_combinators.borrow_mut().insert(name, kind);
    }
    // N23c: register the file's error classes (`class X extends Error`) —
    // `throw new X(..)` inside a helper body encodes the tagged JSON and
    // `e instanceof X` checks the tag (create_order afterHistoryVerify).
    ctx.error_classes = stmt::scan_error_classes(&program);

    // Pre-scan: `let X = []` + `.push(...)` / `.map(...)` usages need a
    // Vec<serde_json::Value> binding (JsonVec) — same promotion the entry
    // path does; without it a helper-local empty array binds as `&[]`
    // (StrArr) and the later `.push()` fails to compile.
    // Batch3 write-through: the planned children's write-back table rides
    // the install (the hoisted frame does not exist yet).
    let nested_plans = nested_fn::plan_nested(fn_decl);
    let nested_wbs = nested_fn::nested_writeback_table(&nested_plans, js_source);
    // P3-3c-2: the helper's artifact-side owner name (the same unique name
    // emit_hoisted parents its children under).
    stmt::install_body_hints(
        &ctx,
        Some(&fn_decl.params),
        &fn_body.statements,
        &nested_wbs,
        &unique_name,
    );
    // P1.8: a helper body may call the module-level `const template = new
    // TemplateFunc()` builder — same program-wide scan as the entry path.
    ctx.template_vars
        .borrow_mut()
        .extend(stmt::scan_template_vars(&program));
    // P1.13: function declarations in this file shadow host-table names.
    ctx.local_fn_names
        .extend(stmt::scan_local_fn_names(&program));
    // A helper body may `pair_split` a module-level literal constant
    // (`makeMultiStepOrderModification(fieldMapping, …)` in
    // routes/32订单修改.js). The entry path collects it; without the same
    // scan here the constant is invisible and the helper fails with
    // `pair_split_literal`, which drops the whole file via the helper gate.
    ctx = ctx.with_literal_const_text(stmt::find_literal_const_text(&program));

    // Extract the function body text (excluding the param list) for
    // use-shape inference. fn_body.span covers `{ ... }`.
    let body_text = &js_source[fn_body.span.start as usize..fn_body.span.end as usize];

    // NB: identifiers colliding with Rust strict keywords (e.g. `type`) are
    // NOT a gate anymore — every binding/assignment emission site escapes
    // through `rust_ident()` (`type` -> `r#type`), so such helpers translate
    // like any other. JS syntax keywords and property names (`.type`,
    // `{type: ...}`) were never identifiers to begin with.

    // Free-identifier scan (batch 10): unresolved idents are entry-scope
    // captures. The pipeline's fixed point (see `helper_capture_scan`) must
    // have listed every one of them in `extra_captures`; if one is missing
    // the capture wiring is broken — fail loudly instead of silently binding
    // an empty string where JS read the entry's local.
    let (unresolved, _bound) = unresolved_free_idents(fn_decl, &ctx);
    let missing: Vec<&str> = unresolved
        .iter()
        .filter(|n| !extra_captures.iter().any(|(c, _)| c == *n))
        .map(|n| n.as_str())
        .collect();
    if let Some(free) = missing.first() {
        return TranslateOutcome::Failed(TranslateError::unsupported(
            "helper_free_ident",
            format!(
                "`{helper_js_name}` references `{free}` which is not a param, local, global const, or declared capture"
            ),
        ));
    }

    // Call-site capture table: when this helper's body calls another
    // capturing helper, the dispatch in expr.rs appends the CALLEE's
    // captures (with the callee's kinds) from this table.
    if let Some(table) = captures_table {
        ctx.helper_captures = table.clone();
    }

    let mut scope = Scope::new();
    let mut prelude = String::new();
    // P5b: prelude bindings are collected here (captures then params, each in
    // args.pop() tail order) and rendered only after the body is translated,
    // so the underscore decision can scan the Rust body text (see the loops).
    let mut binds: Vec<(String, String, String)> = Vec::new();

    // Cross-fn captures (batch 10): they ride LAST in `args` (after the JS
    // params), so pop them BEFORE the params — same tail-arg contract as the
    // nested-fn hoist. Unused-mut kill, LOCAL scope: the capture shadows are
    // fn-private bindings (`args.pop()` copies), so `mut` iff THIS body's
    // own writes claim them (the shared `ctx.mut_targets` carries the entry
    // body's writes to same-named bindings and would over-mute a read-only
    // capture). The entry scan already made the OUTER decl mutable for every
    // write made here; the shadow only needs `mut` for writes made here.
    let capture_writes = {
        let mut w = stmt::scan_mut_targets(None, &fn_body.statements);
        w.extend(stmt::scan_iter_write_through_roots(&fn_body.statements));
        w
    };
    // N48-2a: `json_sort_roots` is NOT consulted here. Its entries are
    // PROJECTION-struct sort roots — the write-back
    // (`order.accept_complete_values = Some(sorted)`) only exists on the
    // main fn's typed binding, never on a nested fn's `args.pop()` VALUE
    // copy of the same name (routes/11 callPayNotify's read-only `order`
    // capture was over-muted by the main fn's sort root). A sort inside a
    // nested body against its own copy goes through the JSON lowering,
    // which the capture_writes scan above already covers.
    let capture_lower_mut = |name: &str| {
        ctx.date_set_roots.borrow().contains(name) || ctx.eval_mut_hints.borrow().contains(name)
    };
    for (name, kind) in extra_captures.iter().rev() {
        // Unread-binding kill (rendered in §P5b below): the underscore decision
        // is deferred until the body is translated, because the Rust body text
        // shows the machine-appended references the JS AST never emits — a
        // dispatch forwarding this capture appends `x.clone(),` inside the
        // body, a hoisted child's capture list does too. A JS-AST scan
        // (`js_body_reads`) misses those and the underscored `vec![.., x.clone(), ..]`
        // then E0434s (workbench531's createOrder chain); the Rust-text scan
        // (same as the `_host` / `_args` plumbing) sees them and keeps the
        // binding plain, while a genuinely-unread capture drops cleanly.
        let emit = ctx.rust_name(name);
        let kw = if capture_writes.contains(name) || capture_lower_mut(name) {
            "let mut"
        } else {
            "let"
        };
        let ty = match kind {
            env::FreeKind::Json => "serde_json::Value",
            env::FreeKind::Num => "i64",
            env::FreeKind::Str => "String",
        };
        // N44: a capture the body WRITES before ever reading (create_intenorder
        // `getParams` writes the outer `params` in every branch before the
        // reads) has no meaningful incoming value — the JS binding is
        // `undefined` until that write. Emit a bare declaration after
        // consuming the positional arg, so the synthesized init is not a dead
        // assignment. `!` marks the bare shape for the renderer.
        let body_src = fn_decl
            .body
            .as_ref()
            .map(|b| &ctx.source[b.span.start as usize..b.span.end as usize])
            .unwrap_or("");
        let bare = !emit.starts_with("r#")
            && capture_writes.contains(name)
            && first_use_is_write(body_src, name);
        let shape = if bare {
            format!("!{ty}")
        } else {
            match kind {
                env::FreeKind::Json => {
                    "serde_json::Value = args.pop().unwrap_or(serde_json::Value::Null)".to_string()
                }
                env::FreeKind::Num => {
                    "i64 = args.pop().map(|d| json_to_js_int(&d)).unwrap_or(0)".to_string()
                }
                env::FreeKind::Str => {
                    "String = args.pop().map(|d| json_to_js_string(&d)).unwrap_or_default()"
                        .to_string()
                }
            }
        };
        binds.push((emit, kw.to_string(), shape.to_string()));
    }

    // Hoist nested `function` declarations before the helper's own body is
    // translated: each becomes a sibling `async fn` item inside the helper
    // body, with the captured free variables appended to `args`.
    let hoisted = {
        let plans = nested_plans;
        if plans.is_empty() {
            String::new()
        } else {
            match nested_fn::emit_hoisted(&mut ctx, &unique_name, &plans, js_source, None) {
                Ok(code) => code,
                Err(e) => return TranslateOutcome::Failed(e),
            }
        }
    };

    // One pass over the body collects the shape facts the param bindings
    // need: which params get re-assigned (plain, member, or through a
    // mutating receiver method), which are re-assigned from a numeric
    // expression, and which are used as a member receiver at all.
    let (mut mutated_params, numeric_params, member_used_params) = helper_param_shapes(fn_decl);
    // Batch3.5 alias write-through: the alias slot write-back assigns into
    // the source param (`list[i] = item.clone()`) — the param needs `let mut`
    // even though the JS never spells an assignment into it (the alias
    // carried the write).
    for source in ctx.alias_write_pairs.borrow().values() {
        mutated_params.insert(source.clone());
    }

    // Collect params: bindings are emitted from the tail (args.pop(), O(1)
    // per binding, missing args still default) while scope declares stay in
    // source order for the body translation.
    let mut params: Vec<(String, ParamKind)> = Vec::new();
    for (i, p) in fn_decl.params.items.iter().enumerate() {
        let Some(name) = p.pattern.get_identifier_name() else {
            return TranslateOutcome::Failed(TranslateError::unsupported(
                "helper_param_destructure",
                format!("`{}` param #{}", helper_js_name, i),
            ));
        };
        let name = name.to_string();
        let mut kind = infer_param_kind(&name, body_text);
        // A `String` binding the body re-assigns from a numeric expression
        // (`if (typeof statusId === "string") statusId = parseInt(statusId)`)
        // really IS a number after that point — JS locals can change type.
        // Bind it as a number so the assignment stays faithful and later
        // `===` comparisons against JSON numbers compare numbers. Restricted
        // to params never used as a member receiver: `x.trim()` / `x["k"]`
        // would only make sense on the string/object shape.
        if matches!(kind, ParamKind::Str)
            && numeric_params.contains(&name)
            && !member_used_params.contains(&name)
        {
            kind = ParamKind::Num;
        }
        params.push((name, kind));
    }
    // Batch3 write-through: JS params this helper mutates through a member
    // write (no plain re-assignment) get their final values appended to every
    // return — `Ok(Value::Array(vec![ret, wb0.clone(), ..]))` — so call sites
    // can assign the slots back (JS passes objects by reference; without the
    // write-back every `orderData["k"] = ..` inside a P5a helper is lost on
    // the `args.pop()` clone). Only Json-kind params participate.
    let writeback_emits: Vec<String> = {
        let (wb_plain, wb_member) =
            stmt::scan_param_writeback(&fn_decl.params, fn_decl.body.as_deref());
        let mut w = Vec::new();
        for (name, kind) in &params {
            if matches!(kind, ParamKind::Json)
                && wb_member.contains(name)
                && !wb_plain.contains(name)
            {
                w.push(ctx.rust_name(name));
            }
        }
        // N48-2c chain conduction: a param this body never writes itself,
        // but a NESTED fn call writes THROUGH its capture of the same name
        // (`queryStaff` capturing `orderData`, mutating it through the
        // staffObj alias) — the call site assigns the capture write-back
        // into THIS param (`order_data = __wb[k]`), a plain machine write
        // the JS scan cannot see, so it must ride the same return contract
        // or the mutation dies at this tier (create_order's five staff
        // fields were lost exactly here). The nested frame is already up
        // (emit_hoisted ran above), so the callee's writeback_captures
        // resolve directly.
        {
            let hits = nested_capture_writeback_names(&ctx, fn_decl.body.as_deref());
            for (name, kind) in &params {
                if matches!(kind, ParamKind::Json)
                    && hits.contains(name)
                    && !wb_plain.contains(name)
                    && !w.contains(&ctx.rust_name(name))
                {
                    w.push(ctx.rust_name(name));
                }
            }
        }
        w
    };
    let saved_writeback = ctx
        .writeback_suffix
        .replace((!writeback_emits.is_empty()).then(|| writeback_emits.clone()));
    for (name, kind) in params.iter().rev() {
        // Params re-assigned in the body (plain `x = ...` or member
        // `x["k"] = ...` / `x.f = ...`) need a mutable binding
        // (create_order.js `orderData["代理商主体"] = ...`).
        // N48-2c: a param riding the write-back contract ALSO needs mut —
        // the call-site write-back assigns into it (`x = __wb[k].clone();`
        // — a machine write the JS scan cannot see).
        let kw = if mutated_params.contains(name.as_str())
            || writeback_emits.iter().any(|w| *w == ctx.rust_name(name))
        {
            "let mut"
        } else {
            "let"
        };
        let emit = ctx.rust_name(name);
        // Unread-binding kill applies here too (rendered at §P5b): a param a
        // hoisted child forwards by name (appended `param.clone() args the JS
        // AST never shows) IS visible to the Rust-body scan below, so it stays
        // plain; a genuinely-unread param becomes `_` (the pop still runs).
        let shape = match kind {
            ParamKind::Json => "serde_json::Value = args.pop().unwrap_or(serde_json::Value::Null)",
            ParamKind::Num => "i64 = args.pop().map(|d| json_to_js_int(&d)).unwrap_or(0)",
            ParamKind::Str => {
                "String = args.pop().map(|d| json_to_js_string(&d)).unwrap_or_default()"
            }
        };
        binds.push((emit, kw.to_string(), shape.to_string()));
    }
    for (name, kind) in &params {
        let var_kind = match kind {
            ParamKind::Json => env::VarKind::JsonValue,
            ParamKind::Num => env::VarKind::Num,
            ParamKind::Str => env::VarKind::Str,
        };
        scope.declare(name, var_kind);
        ctx.param_names.borrow_mut().insert(name.clone());
    }
    // Captures are unbound in the helper body (that's what makes them
    // captures), so they never collide with params/locals above.
    for (name, kind) in extra_captures {
        let var_kind = match kind {
            env::FreeKind::Json => env::VarKind::JsonValue,
            env::FreeKind::Num => env::VarKind::Num,
            env::FreeKind::Str => env::VarKind::Str,
        };
        scope.declare(name, var_kind);
    }

    // P7: bare-declaration definite-assignment over the helper's own body —
    // proven names emit without the synthesized default (same rationale as
    // the entry path in program.rs). Cleared first so an entry/sibling
    // verdict never leaks into this body.
    {
        let mut ok = ctx.definite_init_ok.borrow_mut();
        ok.clear();
        ok.extend(crate::rust_translator::stmt::bare_definite_inits(fn_body));
        let mut dead = ctx.dead_init_decls.borrow_mut();
        dead.clear();
        dead.extend(crate::rust_translator::stmt::dead_init_decls(fn_body));
        let mut fold = ctx.fold_init_decls.borrow_mut();
        fold.clear();
        fold.extend(crate::rust_translator::stmt::foldable_init_decls(fn_body));
    }

    // N23f: the file's own `const fields` text (None when the file has no
    // fields literal) — `load(code, fields)` inside the helper body needs it.
    // B5b: a body ending in a top-level `return` gets the tail form (the
    // implicit-return fallback below is then dead — unreachable expression).
    let mut body_code = match translate_fn_body_with_tail_ret(
        &fn_body.statements,
        &ctx,
        &mut scope,
        &fields_literal,
    ) {
        Ok(code) => code,
        Err(e) => return TranslateOutcome::Failed(e),
    };
    // P6: translator residual-bind underscore pass over the helper body (the
    // JS-uses gate uses the helper's own fn AST; the prelude bindings are
    // §P5b's and are not touched here). Must run BEFORE §P5b so the prelude
    // word scan sees the renamed `_x` spellings.
    underscore_residual_binds(&mut body_code, fn_decl, &ctx);
    // Batch3: the write-back suffix only governs THIS body's returns —
    // restore before the implicit tail is rendered.
    ctx.writeback_suffix.replace(saved_writeback);
    let implicit_ret =
        if crate::rust_translator::stmt::body_never_falls_through(&fn_body.statements) {
            String::new()
        } else if writeback_emits.is_empty() {
            "    Ok(serde_json::Value::Null)\n".to_string()
        } else {
            let mut elems = vec!["serde_json::Value::Null".to_string()];
            elems.extend(writeback_emits.iter().map(|w| format!("{w}.clone()")));
            format!(
                "    Ok(serde_json::Value::Array(vec![{}]))\n",
                elems.join(", ")
            )
        };

    // §P5b — render the collected prelude bindings. A binding the body never
    // references is underscored (`_x`): `args.pop()` still runs (the caller
    // always appends the value), only the value stops being tracked. The scan
    // covers the translated Rust body text, so the machine-appended references
    // a JS AST scan cannot see (a dispatch forwarding this capture appends
    // `x.clone()` inside its body; a hoisted child's capture list does too)
    // keep the name plain — this is the fix for the E0434 that a JS-AST
    // scan produced (workbench531's createOrder chain). `r#`-raw names cannot
    // be prefixed and stay alive; the word scan is conservative (a string
    // literal hit counts as used — safe).
    for (emit, kw, shape) in &binds {
        let name =
            if emit.starts_with("r#") || body_uses_word(&format!("{hoisted}{body_code}"), emit) {
                emit.clone()
            } else {
                format!("_{emit}")
            };
        if let Some(ty) = shape.strip_prefix('!') {
            prelude.push_str("    let _ = args.pop();\n");
            prelude.push_str(&format!("    let mut {name}: {ty};\n"));
        } else {
            prelude.push_str(&format!("    {kw} {name}: {shape};\n"));
        }
    }

    // Unused-mut kill: `args` is popped only when the helper HAS params or
    // cross-fn captures — a parameterless helper binds nothing, no `mut`.
    let args_kw = if prelude.is_empty() { "" } else { "mut " };
    // Same `_host` / `_args` plumbing rule as the hoisted nested fns
    // (nested_fn.rs): the dispatcher calls helpers by position, the word
    // scan is conservative (a string-literal hit reads as used — safe).
    let host_param = if body_uses_word(&format!("{prelude}{hoisted}{body_code}"), "host") {
        "host"
    } else {
        "_host"
    };
    let args_param = if prelude.is_empty() && !body_uses_word(&body_code, "args") {
        "_args".to_string()
    } else {
        format!("{args_kw}args")
    };
    // M3: the P5a helper's own signature channel (the hoisted children
    // inside read ctx.js_error_channel directly).
    let err_ty = if js_error_channel {
        "JsError"
    } else {
        "String"
    };
    let code = format!(
        "         /// Auto-translated helper (P5a same-tier direct call).\n\
         pub async fn {rust_fn}({host_param}: &dyn Host, {args_param}: Vec<serde_json::Value>) -> Result<serde_json::Value, {err_ty}> {{\n\
         {prelude}\
         {hoisted}\
         {body_code}\
         {implicit_ret}\
         }}\n",
        rust_fn = rust_fn,
        host_param = host_param,
        args_param = args_param,
        err_ty = err_ty,
        prelude = prelude,
        hoisted = hoisted,
        body_code = body_code,
        implicit_ret = implicit_ret,
    );
    TranslateOutcome::Translated(code)
}

/// N48-2c: JS names written through a nested fn's CAPTURE write-back, called
/// anywhere in `body`'s own statement list (hoisted nested `function`
/// declarations are skipped — their calls belong to their own tier). The
/// nested frame must already be up (`emit_hoisted` ran): the callee's
/// `writeback_captures` resolve through `lookup_nested`.
fn nested_capture_writeback_names<'a>(
    ctx: &RouteCtx<'a>,
    body: Option<&oxc::ast::ast::FunctionBody<'a>>,
) -> std::collections::HashSet<String> {
    use oxc::ast::ast::{CallExpression, Expression, Statement};
    use oxc::ast_visit::{Visit, walk};

    struct Scan<'a, 'b> {
        ctx: &'b RouteCtx<'a>,
        hits: std::collections::HashSet<String>,
    }
    impl<'a, 'b> Visit<'a> for Scan<'a, 'b> {
        fn visit_statement(&mut self, it: &Statement<'a>) {
            if matches!(it, Statement::FunctionDeclaration(_)) {
                return;
            }
            walk::walk_statement(self, it);
        }
        fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
            if let Expression::Identifier(id) = &it.callee {
                if let Some(b) = self.ctx.lookup_nested(id.name.as_str()) {
                    for cap in &b.writeback_captures {
                        self.hits.insert(cap.clone());
                    }
                }
            }
            walk::walk_call_expression(self, it);
        }
    }
    let mut scan = Scan {
        ctx,
        hits: std::collections::HashSet::new(),
    };
    if let Some(b) = body {
        for s in &b.statements {
            scan.visit_statement(s);
        }
    }
    scan.hits
}

fn helper_param_shapes(
    fn_decl: &Function<'_>,
) -> (
    std::collections::HashSet<String>,
    std::collections::HashSet<String>,
    std::collections::HashSet<String>,
) {
    use oxc::ast::ast::{
        AssignmentExpression, AssignmentOperator, CallExpression, Expression,
        SimpleAssignmentTarget, Statement, UnaryOperator,
    };
    use oxc::ast_visit::{Visit, walk};

    struct ParamShapeScan {
        assigned: std::collections::HashSet<String>,
        numeric: std::collections::HashSet<String>,
        member: std::collections::HashSet<String>,
    }

    /// Numerically typed by construction in JS: a literal, `parseInt` /
    /// `parseFloat` / `Number`, unary `+`/`-`, or a `- * / %` result
    /// (those coerce both operands to numbers). `+` is deliberately
    /// excluded — it may be string concatenation.
    fn numeric_rhs(e: &Expression) -> bool {
        use oxc::ast::ast::BinaryOperator::*;
        match e {
            Expression::NumericLiteral(_) => true,
            Expression::UnaryExpression(u) => matches!(
                u.operator,
                UnaryOperator::UnaryNegation | UnaryOperator::UnaryPlus
            ),
            Expression::CallExpression(c) => match &c.callee {
                Expression::Identifier(id) => {
                    matches!(id.name.as_str(), "parseInt" | "parseFloat" | "Number")
                }
                _ => false,
            },
            Expression::BinaryExpression(b) => matches!(
                b.operator,
                Subtraction | Multiplication | Division | Remainder
            ),
            _ => false,
        }
    }

    /// Methods that mutate their receiver in the emitted Rust (`&mut`
    /// required even though JS spells them as ordinary calls). `shift` is
    /// deliberately absent — its lowering clones the receiver in every
    /// shape and never writes the binding.
    fn mutates_receiver(name: &str) -> bool {
        matches!(
            name,
            "push" | "pop" | "unshift" | "splice" | "reverse" | "sort" | "fill"
        )
    }

    /// N23c: the ROOT identifier of an assignment-target member chain —
    /// `orderData["副宽装机"]["装机详细地址"] = ..` roots at `orderData`
    /// (the intermediate `c.object` is itself a ComputedMemberExpression,
    /// not an Identifier; the plain direct-ident check missed the chain).
    fn member_chain_root(e: &Expression) -> Option<String> {
        match e {
            Expression::Identifier(id) => Some(id.name.to_string()),
            Expression::StaticMemberExpression(m) => member_chain_root(&m.object),
            Expression::ComputedMemberExpression(c) => member_chain_root(&c.object),
            _ => None,
        }
    }

    impl<'a> Visit<'a> for ParamShapeScan {
        fn visit_statement(&mut self, it: &Statement<'a>) {
            // A named nested fn is hoisted into a standalone helper whose
            // captured outer bindings arrive as VALUE parameters — its body
            // writes land on the helper's own copies and never mutate THIS
            // helper's params. Skip the whole declaration so a capture write
            // inside the nested fn cannot flag this helper's read-only param
            // as mutated (create_order `makeLanInfo(orderData)`: queryStaff
            // writes the capture `orderData["关联网点"]`, but the hoisted
            // helper receives a clone and the wrapper's param stays
            // read-only). Arrow callbacks stay walked: the forEach lowering
            // inlines them into this body.
            if matches!(it, Statement::FunctionDeclaration(_)) {
                return;
            }
            walk::walk_statement(self, it);
        }

        fn visit_simple_assignment_target(&mut self, it: &SimpleAssignmentTarget<'a>) {
            match it {
                SimpleAssignmentTarget::AssignmentTargetIdentifier(id) => {
                    self.assigned.insert(id.name.to_string());
                }
                SimpleAssignmentTarget::StaticMemberExpression(m) => {
                    if let Some(root) = member_chain_root(&m.object) {
                        self.assigned.insert(root);
                    }
                }
                SimpleAssignmentTarget::ComputedMemberExpression(c) => {
                    if let Some(root) = member_chain_root(&c.object) {
                        self.assigned.insert(root);
                    }
                }
                _ => {}
            }
            walk::walk_simple_assignment_target(self, it);
        }

        fn visit_assignment_expression(&mut self, it: &AssignmentExpression<'a>) {
            if it.operator == AssignmentOperator::Assign {
                if let oxc::ast::ast::AssignmentTarget::AssignmentTargetIdentifier(id) = &it.left {
                    if numeric_rhs(&it.right) {
                        self.numeric.insert(id.name.to_string());
                    }
                }
            }
            walk::walk_assignment_expression(self, it);
        }

        fn visit_call_expression(&mut self, it: &CallExpression<'a>) {
            // `xs.push(..)` / `xs.splice(..)` needs a `let mut` receiver.
            if let Expression::StaticMemberExpression(m) = &it.callee {
                if mutates_receiver(m.property.name.as_str()) {
                    if let Expression::Identifier(id) = &m.object {
                        self.assigned.insert(id.name.to_string());
                    }
                }
                // N11a: a WRITE-THROUGH forEach —
                // `param["A"]?.["B"]?.forEach(val => { val["K"] = x })`.
                // The element write lowers to a `gm` mut chain rooted at
                // the receiver (`gm(&mut param, ...)`), so the receiver
                // needs a `let mut` binding even though it is never
                // assigned directly.
                if m.property.name.as_str() == "forEach" {
                    if let Some(Expression::ArrowFunctionExpression(af)) =
                        it.arguments.first().and_then(|a| a.as_expression())
                    {
                        if let Some(p0) = af
                            .params
                            .items
                            .first()
                            .and_then(|p| p.pattern.get_identifier_name())
                        {
                            if stmt::arrow_writes_param(af, p0.as_str()) {
                                let root = match &m.object {
                                    Expression::Identifier(id) => Some(id.name.to_string()),
                                    e => expr::member_chain_root_links(e).map(|(r, _)| r),
                                };
                                if let Some(r) = root {
                                    self.assigned.insert(r);
                                }
                            }
                        }
                    }
                }
            }
            walk::walk_call_expression(self, it);
        }

        fn visit_unary_expression(&mut self, it: &oxc::ast::ast::UnaryExpression<'a>) {
            // `delete obj[key]` / `delete obj.key` lowers to
            // `obj.as_object_mut()...remove(..)` — a `&mut` borrow the
            // binding must host (531触客失败 removeEmptyInPlace).
            if it.operator == UnaryOperator::Delete {
                match &it.argument {
                    Expression::StaticMemberExpression(m) => {
                        if let Expression::Identifier(id) = &m.object {
                            self.assigned.insert(id.name.to_string());
                        }
                    }
                    Expression::ComputedMemberExpression(c) => {
                        if let Expression::Identifier(id) = &c.object {
                            self.assigned.insert(id.name.to_string());
                        }
                    }
                    _ => {}
                }
            }
            walk::walk_unary_expression(self, it);
        }

        fn visit_static_member_expression(
            &mut self,
            it: &oxc::ast::ast::StaticMemberExpression<'a>,
        ) {
            if let Expression::Identifier(id) = &it.object {
                self.member.insert(id.name.to_string());
            }
            walk::walk_static_member_expression(self, it);
        }

        fn visit_computed_member_expression(
            &mut self,
            it: &oxc::ast::ast::ComputedMemberExpression<'a>,
        ) {
            if let Expression::Identifier(id) = &it.object {
                self.member.insert(id.name.to_string());
            }
            walk::walk_computed_member_expression(self, it);
        }
    }
    let mut scan = ParamShapeScan {
        assigned: std::collections::HashSet::new(),
        numeric: std::collections::HashSet::new(),
        member: std::collections::HashSet::new(),
    };
    scan.visit_function(fn_decl, oxc::syntax::scope::ScopeFlags::empty());
    (scan.assigned, scan.numeric, scan.member)
}

/// Returns the Rust helper function name that `translate_helper_fn`
/// produces for a given symbol-table unique name. Callers (pipeline)
/// use this to register the direct-call target in `fn_lookup.rust_fn`.
pub fn helper_rust_fn_name(unique_name: &str) -> String {
    format!("helper_{}", unique_name)
}

#[derive(Clone, Copy)]
pub(crate) enum ParamKind {
    Json,
    Num,
    Str,
}

/// Heuristic use-shape inference: scan `body` (the function body text)
/// for occurrences of `name` as a whole word and classify by context.
/// Member access wins (most specific); then arithmetic/comparison;
/// default is Str (covers host &str params, template interpolation, and
/// bare pass-through — the common case for scalar params like `code`).
///
/// `string_members_are_str`: when the value is KNOWN to be a &str
/// (a lib-layer param declared `Str`), a String-prototype member read
/// (`name.length`, `name.substring(..)`) is a STRING operation, not a
/// JSON signal. For free variables / nested-fn params the runtime type
/// is unknown — `.length` there may well be an array's, so the member
/// signal must stay JSON (conservative) and the flag is false.
pub(crate) fn infer_param_kind(name: &str, body: &str) -> ParamKind {
    infer_param_kind_inner(name, body, false)
}

/// The lib-param flavor: `&str` is part of the declared signature, so
/// String-prototype members classify as string operations (see
/// [`infer_param_kind`]).
pub(crate) fn infer_lib_param_kind(name: &str, body: &str) -> ParamKind {
    infer_param_kind_inner(name, body, true)
}

fn infer_param_kind_inner(name: &str, body: &str, string_members_are_str: bool) -> ParamKind {
    let n = name.as_bytes();
    // Attribution note: `blank_string_literals` here (blanking string
    // CONTENT so `"text-decoration: underline;"` cannot feed the `text`
    // param a bogus subtraction signal) turned out to REGRESS the
    // free-variable inference wholesale — several dozen helpers' JSON
    // evidence accidentally lived inside string literal content, and 9
    // files dropped. The blank stays OFF; the textual scan keeps its
    // historic (noise-inclusive) behaviour for free vars, and the lib
    // param path avoids the noise differently (infer_lib_param_kind's
    // String-member whitelist — the util.js &str params whose signals
    // matter are all outside string literals).
    let b: &[u8] = body.as_bytes();
    let mut has_json = false;
    let mut has_num = false;
    let mut i = 0;
    while i + n.len() <= b.len() {
        classify_param_use(b, i, n, &mut has_json, &mut has_num, string_members_are_str);
        i += 1;
    }
    if has_json {
        ParamKind::Json
    } else if has_num {
        ParamKind::Num
    } else {
        ParamKind::Str
    }
}

/// The String.prototype-only members the corpus uses. A `.<member>` read
/// on a `&str`-declared lib param through one of these is a STRING
/// operation, not evidence of a JSON value (arrays share several names —
/// `indexOf`, `includes`, `slice`, `concat`, `split` — so those stay OUT
/// of this list and keep signaling JSON, the conservative side).
const STRING_ONLY_MEMBERS: &[&str] = &[
    "length",
    "toString",
    "trim",
    "trimStart",
    "trimEnd",
    "substring",
    "substr",
    "toUpperCase",
    "toLowerCase",
    "charAt",
    "charCodeAt",
    "codePointAt",
    "startsWith",
    "endsWith",
    "padStart",
    "padEnd",
    "repeat",
    "replace",
    "replaceAll",
    "at",
    "normalize",
    "localeCompare",
    "search",
    "match",
    "matchAll",
];

/// True when `b[pos..]` starts (after the `.`) with a String.prototype-only
/// member name followed by a non-ident byte — `idCard.length``,
/// `idCard.substring(`, `raw?.trim`. Bytes before `pos` (the dot) are the
/// caller's context; this only classifies the member token.
fn is_string_member(b: &[u8], pos: usize) -> bool {
    let mut end = pos;
    while end < b.len() && (b[end].is_ascii_alphanumeric() || b[end] == b'_') {
        end += 1;
    }
    if end == pos {
        return false;
    }
    STRING_ONLY_MEMBERS
        .iter()
        .any(|m| &b[pos..end] == m.as_bytes())
}

fn classify_param_use(
    b: &[u8],
    i: usize,
    n: &[u8],
    has_json: &mut bool,
    has_num: &mut bool,
    string_members_are_str: bool,
) {
    if &b[i..i + n.len()] == n {
        let before = if i > 0 { Some(b[i - 1]) } else { None };
        let after = if i + n.len() < b.len() {
            Some(b[i + n.len()])
        } else {
            None
        };
        let before_ident = before
            .map(|c| c.is_ascii_alphanumeric() || c == b'_')
            .unwrap_or(false);
        let after_ident = after
            .map(|c| c.is_ascii_alphanumeric() || c == b'_')
            .unwrap_or(false);
        if !before_ident && !after_ident {
            // N22: the char AFTER the ident skips whitespace — a
            // method chain may break the line
            // (`attrList\n    .filter(..)`, ai_gen getAttrValuesJoined);
            // the raw next byte missed the `.` and the param inferred
            // Str, failing filter_recv_type.
            let mut after_ws = i + n.len();
            while after_ws < b.len() && matches!(b[after_ws], b' ' | b'\t' | b'\n' | b'\r') {
                after_ws += 1;
            }
            let after_nonspace = if after_ws < b.len() {
                Some(b[after_ws])
            } else {
                None
            };
            // member access: `name.`, `name?.`, `name[`, `name?[` — for a
            // KNOWN-&str lib param (`string_members_are_str`, see
            // infer_param_kind) a STRING-PROTOTYPE member (`name.length`,
            // `name.substring(..)`, util.js getAgeFromIDCard) is NOT a
            // JSON signal: the &str boundary means those reads are string
            // operations, and the Value-izing round-trip LOSSily re-typed
            // pure-digit strings ("440102199001011234" -> Value::Number)
            // so every later `.as_str()` read None. For runtime-unknown
            // free vars the member stays a JSON signal (an array's
            // `.length` is array evidence).
            if after_nonspace == Some(b'.')
                && !(string_members_are_str && is_string_member(b, after_ws + 1))
            {
                *has_json = true;
            }
            if after_nonspace == Some(b'?') && after_ws + 1 < b.len() {
                let next = b[after_ws + 1];
                if next == b'[' {
                    *has_json = true;
                }
                // `name?.<str-method>` — optional string member access.
                if next == b'.' && !(string_members_are_str && is_string_member(b, after_ws + 2)) {
                    *has_json = true;
                }
            }
            if after_nonspace == Some(b'[') {
                *has_json = true;
            }
            // `(name || [])` — the null-safe ARRAY fallback idiom. The name
            // itself carries no member evidence, but the empty-array RHS
            // proves the value is a JSON array at runtime (routes/164
            // `(list || []).filter(..)`). A `|| ""` default stays a string
            // signal (no match here).
            if after_nonspace == Some(b'|') && after_ws + 1 < b.len() && b[after_ws + 1] == b'|' {
                let mut k = after_ws + 2;
                while k < b.len() && matches!(b[k], b' ' | b'\t' | b'\n' | b'\r') {
                    k += 1;
                }
                if b.get(k) == Some(&b'[') {
                    *has_json = true;
                }
            }
            // Iterated by a for-of loop — `for (const x of name)` — so it
            // is a JSON array at runtime, not a string. (A bare-identifier
            // param with only `!name` / membership tests would otherwise
            // infer Str and break Array.isArray / iteration.) The name
            // FOLLOWS the `of`, so look backwards over whitespace.
            {
                let mut k = i;
                while k > 0 && (b[k - 1] == b' ' || b[k - 1] == b'\t') {
                    k -= 1;
                }
                if k >= 2 && &b[k - 2..k] == b"of" {
                    // Preceded by `of` — but exclude `typeof name` /
                    // `instanceof name` by requiring a non-ident char
                    // before the `of` (or string start).
                    let ok = k == 2 || !(b[k - 3].is_ascii_alphanumeric() || b[k - 3] == b'_');
                    if ok {
                        *has_json = true;
                    }
                }
            }
            // Passed to an `Object.*` introspection builtin — notably
            // `Object.keys(cardNumberMap)` (routes/177 `checkCount`): the
            // argument is an object at runtime even though the helper body
            // never indexes it directly. Without this the param infers
            // Str and `Object.keys` lowers to a call on `String`.
            // Look backwards over whitespace for `Object.keys(` /
            // `Object.values(` / `Object.entries(`.
            {
                let mut j = i;
                while j > 0 && matches!(b[j - 1], b' ' | b'\t' | b'\n' | b'\r') {
                    j -= 1;
                }
                if j > 0 && b[j - 1] == b'(' {
                    let mut m = j - 1;
                    while m > 0 && matches!(b[m - 1], b' ' | b'\t' | b'\n' | b'\r') {
                        m -= 1;
                    }
                    // `name)` — expect the callee token right before `(`.
                    // N22e: `assign` joins the table — `Object.assign(
                    // basic_param, {...})` (routes/47) MUTATES an object
                    // target; as a bare call argument it otherwise infers
                    // Str and `object_assign_target_type` fails.
                    for (fname, flen) in [
                        ("keys", 4usize),
                        ("values", 6),
                        ("entries", 7),
                        ("assign", 6),
                    ] {
                        if m >= flen && &b[m - flen..m] == fname.as_bytes() {
                            // Require `Object.` (with optional ws) directly
                            // before the method name.
                            let mut p = m - flen;
                            while p > 0 && matches!(b[p - 1], b' ' | b'\t' | b'\n' | b'\r') {
                                p -= 1;
                            }
                            if p > 0 && b[p - 1] == b'.' {
                                let mut q = p - 1;
                                while q > 1 && matches!(b[q - 1], b' ' | b'\t' | b'\n' | b'\r') {
                                    q -= 1;
                                }
                                if q >= 6 && &b[q - 6..q] == b"Object" {
                                    *has_json = true;
                                }
                            }
                        }
                    }
                }
            }
            // Tested by `Array.isArray(name)` — the param is a runtime
            // UNION (`string | string[]`, routes/164 findLatestByKeyword's
            // `keywords`). Its static type cannot be either scalar, so it
            // binds as a dynamic JSON value: the test becomes
            // `Value::is_array()` and the `[name]` fallback wraps the
            // string form.
            {
                let mut j = i;
                while j > 0 && matches!(b[j - 1], b' ' | b'\t' | b'\n' | b'\r') {
                    j -= 1;
                }
                if j > 0 && b[j - 1] == b'(' {
                    let mut m = j - 1;
                    while m > 0 && matches!(b[m - 1], b' ' | b'\t' | b'\n' | b'\r') {
                        m -= 1;
                    }
                    if m >= 7 && &b[m - 7..m] == b"isArray" {
                        let mut p = m - 7;
                        while p > 0 && matches!(b[p - 1], b' ' | b'\t' | b'\n' | b'\r') {
                            p -= 1;
                        }
                        if p > 0 && b[p - 1] == b'.' {
                            let mut q = p - 1;
                            while q > 0 && matches!(b[q - 1], b' ' | b'\t' | b'\n' | b'\r') {
                                q -= 1;
                            }
                            if q >= 5 && &b[q - 5..q] == b"Array" {
                                *has_json = true;
                            }
                        }
                    }
                }
            }
            // `<lhs> = <param>` where `<lhs>[` (DYNAMIC index) appears
            // later in the body — the param flows into a dynamically
            // indexed local (getNestedValue in control_auto_blacklist:
            // `let current = obj; ... current = current[key];`), so it
            // is a JSON object, not a string. Without this the param
            // infers Str and `current[key]` reports
            // `string_method_in_chain`.
            {
                let mut j = i;
                while j > 0 && matches!(b[j - 1], b' ' | b'\t') {
                    j -= 1;
                }
                if j > 0
                    && b[j - 1] == b'='
                    && (j < 2 || !matches!(b[j - 2], b'=' | b'!' | b'<' | b'>'))
                {
                    // Read the LHS identifier before the `=`.
                    let mut e = j - 1;
                    while e > 0 && matches!(b[e - 1], b' ' | b'\t') {
                        e -= 1;
                    }
                    let mut s = e;
                    while s > 0 && (b[s - 1].is_ascii_alphanumeric() || b[s - 1] == b'_') {
                        s -= 1;
                    }
                    if s < e {
                        let lhs = &b[s..e];
                        // Does `<lhs>[<non-literal>` appear anywhere?
                        let mut k = 0;
                        while k + lhs.len() < b.len() {
                            if &b[k..k + lhs.len()] == lhs {
                                let before_ok = k == 0
                                    || !(b[k - 1].is_ascii_alphanumeric() || b[k - 1] == b'_');
                                if before_ok && b.get(k + lhs.len()) == Some(&b'[') {
                                    // A static string index (`x["k"]`)
                                    // is a member read, not dynamic.
                                    let mut w = k + lhs.len() + 1;
                                    while w < b.len() && matches!(b[w], b' ' | b'\t') {
                                        w += 1;
                                    }
                                    if w < b.len() && b[w] != b'"' && b[w] != b'\'' {
                                        *has_json = true;
                                        break;
                                    }
                                }
                            }
                            k += 1;
                        }
                    }
                }
            }
            // First argument of the template-builder `.list(...)`: the
            // argument is an ARRAY at runtime even though the body never
            // indexes it (`template.list(orderList, (code) => ...)`,
            // man_set_status). Without this the param infers Str and the
            // builder reports `list_recv_type: array argument is
            // string`. Same backward-scan shape as the `Object.*` block
            // above: whitespace, `(`, the `list` token, whitespace, `.`.
            {
                let mut a = i + n.len();
                while a < b.len() && matches!(b[a], b' ' | b'\t') {
                    a += 1;
                }
                if matches!(b.get(a), Some(b',') | Some(b')')) {
                    let mut j = i;
                    while j > 0 && matches!(b[j - 1], b' ' | b'\t' | b'\n' | b'\r') {
                        j -= 1;
                    }
                    if j > 0 && b[j - 1] == b'(' {
                        let mut m = j - 1;
                        while m > 0 && matches!(b[m - 1], b' ' | b'\t' | b'\n' | b'\r') {
                            m -= 1;
                        }
                        // `name` sits right after the `(` — expect the
                        // callee token `list` immediately before it.
                        if m >= 4 && &b[m - 4..m] == b"list" {
                            let mut p = m - 4;
                            while p > 0 && matches!(b[p - 1], b' ' | b'\t' | b'\n' | b'\r') {
                                p -= 1;
                            }
                            if p > 0 && b[p - 1] == b'.' {
                                *has_json = true;
                            }
                        }
                    }
                }
            }
            // N22: trailing (init) argument of a `.reduce(..)` call —
            // `path.split('.').reduce((o, k) => o?.[k] .., obj)`
            // (remind_task getNestedValue): the accumulator seed is a
            // JSON object. Walk backward from the ident with a
            // delimiter-depth counter to find the enclosing call's `(`;
            // require the callee token to be `reduce` and a top-level
            // `,` between the paren and the ident (the reducer fn is the
            // first argument, so the ident must not be alone).
            {
                let mut depth = 0i64;
                let mut m = i;
                while m > 0 {
                    m -= 1;
                    match b[m] {
                        b')' | b']' | b'}' => depth += 1,
                        b'(' | b'[' | b'{' => {
                            if depth == 0 {
                                let mut p = m;
                                while p > 0 && matches!(b[p - 1], b' ' | b'\t' | b'\n' | b'\r') {
                                    p -= 1;
                                }
                                if p >= 6 && &b[p - 6..p] == b"reduce" {
                                    let mut d2 = 0i64;
                                    let mut has_comma = false;
                                    let mut q = m + 1;
                                    while q < i {
                                        match b[q] {
                                            b'(' | b'[' | b'{' => d2 += 1,
                                            b')' | b']' | b'}' => d2 -= 1,
                                            b',' if d2 == 0 => has_comma = true,
                                            _ => {}
                                        }
                                        q += 1;
                                    }
                                    if has_comma {
                                        *has_json = true;
                                    }
                                }
                                break;
                            }
                            depth -= 1;
                        }
                        _ => {}
                    }
                }
            }
            // Arg 0 of an installed `iter_callback` inline library
            // (`searchAllCard(order, card => …)`): the helper walks the
            // raw order JSON by dynamic key, so the value must be a JSON
            // object even when the body never touches a member of it.
            // The callee name is matched against the CONFIGURED table —
            // no corpus name is hard-coded here.
            {
                let mut a = i + n.len();
                while a < b.len() && matches!(b[a], b' ' | b'\t' | b'\n' | b'\r') {
                    a += 1;
                }
                if matches!(b.get(a), Some(b',') | Some(b')')) {
                    let mut j = i;
                    while j > 0 && matches!(b[j - 1], b' ' | b'\t' | b'\n' | b'\r') {
                        j -= 1;
                    }
                    if j > 0 && b[j - 1] == b'(' {
                        // Read the callee identifier ending at `j - 1`.
                        let mut end = j - 1;
                        while end > 0 && matches!(b[end - 1], b' ' | b'\t' | b'\n' | b'\r') {
                            end -= 1;
                        }
                        let mut start = end;
                        while start > 0
                            && (b[start - 1].is_ascii_alphanumeric() || b[start - 1] == b'_')
                        {
                            start -= 1;
                        }
                        if start < end {
                            let callee = std::str::from_utf8(&b[start..end]).unwrap_or("");
                            if crate::inline_libraries::iter_callback(callee).is_some() {
                                *has_json = true;
                            }
                        }
                    }
                }
            }
            // arithmetic / comparison: skip whitespace between the
            // name and a potential operator on either side
            // (`stayTime > 24`, `a + name`).
            let after_ws_pos = {
                let mut j = i + n.len();
                while j < b.len()
                    && (b[j] == b' ' || b[j] == b'\t' || b[j] == b'\n' || b[j] == b'\r')
                {
                    j += 1;
                }
                j
            };
            let after_ws = if after_ws_pos < b.len() {
                Some(b[after_ws_pos])
            } else {
                None
            };
            let before_ws_pos = {
                let mut j = i;
                while j > 0
                    && (b[j - 1] == b' '
                        || b[j - 1] == b'\t'
                        || b[j - 1] == b'\n'
                        || b[j - 1] == b'\r')
                {
                    j -= 1;
                }
                j
            };
            let before_ws = if before_ws_pos > 0 {
                Some(b[before_ws_pos - 1])
            } else {
                None
            };
            // `name + <operand>`: JS `+` is string concat when the
            // operand is a string literal — don't infer Num then
            // (e.g. `code + "|"` is concat, `code` stays &str).
            if let Some(c) = after_ws {
                if c == b'+' {
                    let mut k = after_ws_pos + 1;
                    while k < b.len()
                        && (b[k] == b' ' || b[k] == b'\t' || b[k] == b'\n' || b[k] == b'\r')
                    {
                        k += 1;
                    }
                    // `name + <operand>` is string concat unless the
                    // operand is clearly NUMERIC — an identifier that is
                    // not a string literal is far more often a string in
                    // this corpus (`code + await padWithZeros(number++)`,
                    // a code string). Only a NUMERIC LITERAL (`0`, `1.5`)
                    // forces the numeric interpretation; a quote, an
                    // identifier, `await`, a call, etc. stay string-y.
                    let is_numeric_lit = k < b.len() && b[k].is_ascii_digit();
                    let is_str_concat =
                        k < b.len() && (b[k] == b'"' || b[k] == b'\'' || b[k] == b'`');
                    // `name++` is an increment — numeric. `k` already
                    // points at the char right after the first `+`
                    // (after_ws), so a second `+` there means `name++`
                    // (routes/49 `padWithZeros(number++)`). The old
                    // `b[k] == b'+' && b[k + 1] == b'+'` was off by one
                    // and never matched.
                    let is_increment = k < b.len() && b[k] == b'+';
                    if (!is_str_concat && is_numeric_lit) || is_increment {
                        *has_num = true;
                    }
                } else if matches!(c, b'>' | b'<' | b'-' | b'*' | b'/') {
                    *has_num = true;
                }
            }
            if let Some(c) = before_ws {
                if c == b'+' {
                    let mut k = before_ws_pos as isize - 1;
                    while k >= 0
                        && (b[k as usize] == b' '
                            || b[k as usize] == b'\t'
                            || b[k as usize] == b'\n'
                            || b[k as usize] == b'\r')
                    {
                        k -= 1;
                    }
                    // `<operand> + name`: likewise only a numeric literal
                    // on the left forces a numeric interpretation.
                    let is_numeric_lit = k >= 0 && b[k as usize].is_ascii_digit();
                    let is_str_concat = k >= 0
                        && (b[k as usize] == b'"'
                            || b[k as usize] == b'\''
                            || b[k as usize] == b'`');
                    if !is_str_concat && is_numeric_lit {
                        *has_num = true;
                    }
                } else if matches!(c, b'>' | b'<' | b'-' | b'*' | b'/') {
                    *has_num = true;
                }
            }
        }
    }
}
