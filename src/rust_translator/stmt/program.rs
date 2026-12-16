//! Program-level entry: populate_lookups, ProgramInput, scan_error_classes
//! and translate_program itself. Pub(crate) via re-export for mod.rs /
//! lib_fn.rs.  Pure move from stmt.rs.
use super::*;

/// Populate `ctx.fn_lookup` and `ctx.const_lookup` from the SymbolTable
/// for one file (local helpers + resolved imports, local consts + imported
/// consts). Shared by `translate_program` (entry) and `translate_helper_fn`
/// (P5a helper), so the helper body sees the same call targets as the
/// entry that will later emit a direct same-tier call into it.
pub fn populate_lookups(
    ctx: &mut RouteCtx,
    rel_path: &str,
    symbol_table: Option<&crate::symbol_table::SymbolTable>,
) {
    let Some(symtab) = symbol_table else { return };
    let Some(file_entry) = symtab.file(rel_path) else {
        return;
    };
    // Local functions (non-entry helpers in this file).
    for &idx in &file_entry.fn_indices {
        let fn_sym = &symtab.fns[idx];
        if !fn_sym.is_entry {
            ctx.fn_lookup.insert(
                fn_sym.js_name.clone(),
                FnLookupInfo {
                    unique_name: fn_sym.unique_name.clone(),
                    is_async: fn_sym.is_async,
                    rust_fn: None,
                },
            );
        }
    }
    // Local consts (immutable inlined; mutable via global_get).
    for &idx in &file_entry.const_indices {
        let const_sym = &symtab.consts[idx];
        if let Some(lit) = &const_sym.literal {
            ctx.const_lookup.insert(
                const_sym.js_name.clone(),
                ConstLookupInfo {
                    kind: lit.kind.clone(),
                    code: lit.code.clone(),
                },
            );
        } else if const_sym.is_mutable {
            ctx.const_lookup.insert(
                const_sym.js_name.clone(),
                ConstLookupInfo {
                    kind: "global".to_string(),
                    code: format!("{}:{}", const_sym.module, const_sym.js_name),
                },
            );
        }
    }
    // Resolved imports: local_name → source module function.
    for imp in &file_entry.imports {
        if let Some(source_file) = &imp.source_file {
            let target_module = symtab
                .module_of_path(source_file)
                .unwrap_or_else(|| crate::symbol_table::module_slug(source_file));
            if let Some(fn_sym) = symtab.fn_by(&target_module, &imp.imported_name) {
                ctx.fn_lookup.insert(
                    imp.local_name.clone(),
                    FnLookupInfo {
                        unique_name: fn_sym.unique_name.clone(),
                        is_async: fn_sym.is_async,
                        rust_fn: None,
                    },
                );
            }
            if let Some(const_sym) = symtab.const_by(&target_module, &imp.imported_name) {
                if let Some(lit) = &const_sym.literal {
                    ctx.const_lookup.insert(
                        imp.local_name.clone(),
                        ConstLookupInfo {
                            kind: lit.kind.clone(),
                            code: lit.code.clone(),
                        },
                    );
                } else if const_sym.is_mutable {
                    ctx.const_lookup.insert(
                        imp.local_name.clone(),
                        ConstLookupInfo {
                            kind: "global".to_string(),
                            code: format!("{}:{}", const_sym.module, const_sym.js_name),
                        },
                    );
                }
            }
        }
    }
}

/// Everything [`translate_program`] needs. Bundled as one value because the
/// translator legitimately needs nine distinct pieces of context — well past
/// clippy's seven-argument ceiling, and four of them are optional, which
/// makes a positional call site impossible to read.
pub struct ProgramInput<'a, 'p> {
    /// Repo-relative JS path (used for handler naming + diagnostics).
    pub rel_path: &'a str,
    pub program: &'a Program<'p>,
    /// Original JS text (JSDoc scraping + snippet reporting).
    pub source: &'a str,
    pub projection_struct: Option<&'a str>,
    pub schema: Option<&'a crate::schema_parser::Schema>,
    /// Entry fn to translate: `route` for route files, `main` for func files.
    pub entry_name: &'a str,
    pub symbol_table: Option<&'a crate::symbol_table::SymbolTable>,
    /// Pass-1 Rust-translated helpers, keyed by unique fn name.
    pub rust_helpers: Option<&'a std::collections::HashMap<String, String>>,
    /// Batch 10: every Rust-translated helper's entry-scope capture list
    /// (unique fn name -> [(js name, marshalling kind)]). Call sites append
    /// the callee's captures (in kind) to the helper's `args` vector.
    pub helper_captures: Option<
        &'a std::collections::HashMap<String, Vec<(String, crate::rust_translator::env::FreeKind)>>,
    >,
    /// Batch3 write-through: unique fn name -> JS param indexes the
    /// translated helper mutates through member writes. Call sites unwrap
    /// the helper's `[ret, wb..]` return array and assign the slots back.
    pub helper_writebacks: Option<&'a std::collections::HashMap<String, Vec<usize>>>,
    /// True when translating a func/ file (`main(req)` entry).
    pub is_func: bool,
    /// S2 gray-release spec: this file's `[typed_entries]` entry, when the
    /// config names this route. The destructured binding deserializes into
    /// the generated struct and the fn's error channel switches to JsError.
    pub typed_entry: Option<&'a crate::config::TypedEntrySpec>,
    /// M3 emission switch: hoisted helper fns inside this file carry
    /// `Result<.., JsError>` when true (the entry's channel is decided by
    /// the caller). Legacy String bodies convert in via `From<String>`.
    pub js_error_channel: bool,
}

/// Translate the whole route program: find `export async function route(...)`,
/// translate its body.
/// N23c — collect module-level `class X extends Error` declarations:
/// class name -> constructor parameter names. The tagged-JSON error
/// encoding (see `expr.rs` `translate_error_class_new` / the instanceof
/// arm) is driven by this table. Only top-level class declarations count.
pub fn scan_error_classes(program: &Program<'_>) -> std::collections::HashMap<String, Vec<String>> {
    let mut out = std::collections::HashMap::new();
    for stmt in &program.body {
        let Statement::ClassDeclaration(cd) = stmt else {
            continue;
        };
        let class: &oxc::ast::ast::Class = cd;
        let Some(id) = class.id.as_ref() else {
            continue;
        };
        let params = class
            .body
            .body
            .iter()
            .find_map(|e| match e {
                oxc::ast::ast::ClassElement::MethodDefinition(m)
                    if m.kind == oxc::ast::ast::MethodDefinitionKind::Constructor =>
                {
                    Some(
                        m.value
                            .params
                            .items
                            .iter()
                            .filter_map(|p| p.pattern.get_identifier_name())
                            .map(|n| n.to_string())
                            .collect::<Vec<_>>(),
                    )
                }
                _ => None,
            })
            .unwrap_or_default();
        out.insert(id.name.to_string(), params);
    }
    out
}

pub fn translate_program(input: ProgramInput<'_, '_>) -> Result<String, TranslateError> {
    let ProgramInput {
        rel_path,
        program,
        source,
        projection_struct,
        schema,
        entry_name: route_name,
        symbol_table,
        rust_helpers,
        helper_captures,
        helper_writebacks,
        is_func,
        typed_entry,
        js_error_channel,
    } = input;
    let mut ctx = RouteCtx::new(rel_path, source, projection_struct);
    ctx.is_func_entry.set(is_func);
    if let Some(s) = schema {
        ctx = ctx.with_schema(s);
    }
    // S2: install this route's typed-entry spec BEFORE the params bind so
    // the destructured binding can deserialize into the generated struct.
    if let Some(spec) = typed_entry {
        ctx = ctx.with_typed_entry(spec.clone());
    }
    // M3: record the emission channel so hoisted helpers pick it up.
    ctx.js_error_channel.set(js_error_channel);
    if let Some(caps) = helper_captures {
        ctx.helper_captures = caps.clone();
    }
    if let Some(wbs) = helper_writebacks {
        ctx.helper_writebacks = wbs.clone();
    }
    ctx = ctx.with_literal_const_text(find_literal_const_text(program));

    // Populate fn_lookup from SymbolTable: local helpers + resolved imports.
    // This lets the translator dispatch calls to non-route functions by name
    // through `host.run_fn_dyn(unique_name, args)` (or, P5a, a direct
    // same-tier call when the helper was Rust-translated) instead of failing
    // the whole file.
    populate_lookups(&mut ctx, rel_path, symbol_table);
    // P5a: mark helpers that were Rust-translated (pass 1 results) so
    // `translate_await_expr` emits a direct same-tier call instead of the
    // by-name `run_fn_dyn` lookup. Maps unique_name -> rust fn name.
    if let Some(helpers) = rust_helpers {
        for info in ctx.fn_lookup.values_mut() {
            if let Some(rust_fn) = helpers.get(&info.unique_name) {
                info.rust_fn = Some(rust_fn.clone());
            }
        }
    }

    // Find the exported async route function.
    // In oxc 0.149, `export async function route(...)` parses as
    // Statement::ExportDeclaration(ModuleDeclaration::ExportDeclaration),
    // whose `declaration` is a Declaration (FunctionDeclaration inside).
    let mut route_fn: Option<&Function<'_>> = None;
    for stmt in &program.body {
        match stmt {
            Statement::ExportDefaultDeclaration(exp) => {
                if let ExportDefaultDeclarationKind::FunctionDeclaration(f) = &exp.declaration {
                    route_fn = Some(f);
                }
            }
            Statement::ExportDeclaration(exp) => {
                if let Declaration::FunctionDeclaration(f) = &exp.declaration {
                    if f.id.as_ref().map(|i| i.name.as_str()) == Some(route_name) {
                        route_fn = Some(f);
                    }
                }
                // `const fields` at top level is also an ExportDeclaration
                // variant — collected below by find_fields_literal.
            }
            Statement::FunctionDeclaration(f)
                if f.id.as_ref().map(|i| i.name.as_str()) == Some(route_name) =>
            {
                route_fn = Some(f);
            }
            _ => {}
        }
    }

    let f = route_fn.ok_or_else(|| TranslateError::NoRouteFunction(rel_path.to_string()))?;

    // N23c: register module-level `class X extends Error` shapes — the
    // constructor parameter list drives the tagged-JSON error encoding
    // (`throw new X(..)` / `e instanceof X`, see the expr.rs arms).
    ctx.error_classes = scan_error_classes(program);

    // Parameter shapes (from corpus scan):
    //   route(code)                    -> 133 files
    //   route(code, extra)             ->  36 files
    //   route(code, {a, b, ...})       -> 150+ files (destructuring)
    // M1.5: accept all three. The destructured fields are typed from their
    // JSDoc @param annotations when they're scalars (e.g. {boolean} timeout
    // -> bool extracted via serde); otherwise they stay Opaque and any
    // dynamic use fails at that point (not at the signature).
    let mut prelude = String::new();
    let mut scope = Scope::new();

    // Body pre-scans run BEFORE the param preludes build: the param bindings
    // gate their `let mut` on the reassignment scan + the member-write hints
    // (`ctx.js_mut_needed`), so the sets must be populated by then. Without
    // this ordering every route param the body reassigns (`audit_remark =
    // ..`) or writes through (`data["day_of_week"] = ..`) compiled as a
    // plain `let` and died on E0384/E0596.
    {
        let body = f
            .body
            .as_ref()
            .ok_or_else(|| TranslateError::unsupported("route_fn_body", "function without body"))?;
        // Batch3 write-through: the planned children's write-back table is
        // needed HERE — the hoisted frame only exists after emit_hoisted,
        // which runs later; the install's call-root scan resolves nested
        // callees through the pre-frame table.
        let plans = crate::rust_translator::nested_fn::plan_nested(f);
        let nested_wbs = crate::rust_translator::nested_fn::nested_writeback_table(&plans, source);
        // P3-3c-2: the entry's artifact-side owner name — the same unique
        // name emit_hoisted parents its children under (single computation,
        // one ground truth).
        let entry_owner = symbol_table
            .map(|st| st.entry_unique_name(rel_path, route_name))
            .unwrap_or_default();
        // Single definition — see `install_body_hints` (the helper and
        // hoisted nested-fn paths call the same thing).
        install_body_hints(
            &ctx,
            Some(&f.params),
            &body.statements,
            &nested_wbs,
            &entry_owner,
        );
    }

    if is_func {
        // func/ entry: `main(req)` / `main(ctx)` — a single identifier param
        // holding the request JSON. The generated Rust handler takes
        // `req: &str`; parse it once into a serde_json::Value local named
        // after the JS param so `req["订单编码"]` / `req.xxx` chains work.
        let items = &f.params.items;
        if items.len() != 1 {
            return Err(TranslateError::unsupported(
                "func_param_count",
                format!("{} params (expected 1)", items.len()),
            ));
        }
        let Some(name) = items.first().and_then(|p| p.pattern.get_identifier_name()) else {
            return Err(TranslateError::unsupported(
                "func_param_shape",
                "expected a plain identifier param",
            ));
        };
        // Unused-mut kill: the func entry's req binding gets `mut` only when
        // the body reassigns or writes through it (`req["订单编码"] = ..` —
        // the member-write hint set); a read-only req binds a plain `let`.
        let req_kw = if ctx.js_mut_needed(&name) {
            "let mut"
        } else {
            "let"
        };
        prelude.push_str(&format!(
            "    {req_kw} {name}: serde_json::Value = serde_json::from_str(req).unwrap_or(serde_json::Value::Null);\n"
        ));
        scope.declare(&name, VarKind::JsonValue);
    } else {
        bind_route_params(f, source, &ctx, &mut scope, &mut prelude)?;
    }

    // Collect the fields declaration content (const fields = `...` at top level)
    // so `load(code, fields)` can inline the literal.
    let fields_literal = find_fields_literal(program);

    // Expand the fields into the route's OWN projection tree (M2 batch4):
    // member chains must stay inside it, otherwise generated Rust references
    // fields absent from the projection struct (compile error, silently
    // reported as "translated OK" by the scan). Mirror the codegen pipeline:
    // SelectionParser -> expand_selection("Event") .
    if let (Some(fields_str), Some(schema)) = (&fields_literal, schema) {
        let selections = crate::projection::SelectionParser::parse(fields_str);
        let tree = crate::projection::expand_selection(&selections, "Event", schema);
        ctx = ctx.with_projection_tree(tree);
    }

    // N29: DIRECT projection-field sort roots install AFTER the projection
    // tree exists (the generic install_body_hints above runs BEFORE the
    // tree is built, so its scan of this hint sees no tree). The sort
    // lowering writes the sorted Vec back into the field (JS in-place
    // semantics), so the root must be `let mut` even for a JS `const`
    // (routes/11 `order.accept_complete_values?.sort(..)`).
    if let Some(body_stmts) = f.body.as_ref().map(|b| b.statements.as_slice()) {
        ctx.json_sort_roots
            .borrow_mut()
            .extend(scan_proj_sort_roots(body_stmts, &ctx));
    }

    let mut out = prelude;

    let body = f
        .body
        .as_ref()
        .ok_or_else(|| TranslateError::unsupported("route_fn_body", "function without body"))?;

    // P1.8: module-level `const template = new TemplateFunc()` bindings — the
    // entry body references them, so the scan runs over the whole program.
    *ctx.template_vars.borrow_mut() = scan_template_vars(program);
    // N38: JS default parameter values of this file's helpers — call sites
    // that omit trailing args must pass the default (not JSON null).
    *ctx.helper_defaults.borrow_mut() = scan_fn_defaults(program);
    // P1.13: function declarations in this file shadow host-table names.
    ctx.local_fn_names
        .extend(super::scan_local_fn_names(program));

    // N19: thunk COMBINATORS (the `tempFuncIf` / `tempFuncList` shape) are
    // registered BEFORE any call site is translated, so the call site can
    // fold the call into an `if` / `map` block. A combinator's function
    // value never escapes, so there is nothing to hoist.
    for (name, kind) in crate::rust_translator::nested_fn::scan_thunk_combinators(program) {
        ctx.thunk_combinators.borrow_mut().insert(name, kind);
    }

    // N23b: register await-THUNKS before anything is translated — the call
    // site may live in a nested fn declared EARLIER than the thunk itself
    // (routes/46.js `agent` L412 calls `tryLock` L443).
    crate::rust_translator::nested_fn::scan_await_thunks(f, &mut ctx);

    // Hoist nested `function` declarations out of the entry body (see
    // `rust_translator::nested_fn`): each becomes a sibling `async fn` item
    // inside this handler body, receiving the captured free variables as
    // trailing `args`. `translate_stmt` emits nothing at the declaration
    // position and every call site resolves through `RouteCtx::lookup_nested`.
    //
    // MUST run AFTER the pre-scans above: a hoisted body is translated here,
    // and it reads `ctx.template_vars` (a nested fn using the module-level
    // `const template = new TemplateFunc()` builder — routes/10.js) and the
    // body hints. Hoisting first made those reads see an empty ctx and the
    // nested body failed as "unknown call: identifier: template".
    {
        let plans = crate::rust_translator::nested_fn::plan_nested(f);
        if !plans.is_empty() {
            let parent = symbol_table
                .map(|st| st.entry_unique_name(rel_path, route_name))
                .unwrap_or_else(|| crate::symbol_table::snake(route_name));
            out.push_str(&crate::rust_translator::nested_fn::emit_hoisted(
                &mut ctx,
                &parent,
                &plans,
                source,
                fields_literal.as_deref(),
            )?);
        }
    }

    // P7: bare-declaration definite-assignment — the names whose every read
    // is dominated by a write emit WITHOUT the synthesized default (the JS's
    // first real write initializes them; the unused_assignments warning on
    // the synthesized value, a value JS never had, disappears).
    // P7: bare-declaration definite-assignment — the names whose every read
    // is dominated by a write emit WITHOUT the synthesized default (the JS's
    // first real write initializes them; the unused_assignments warning on
    // the synthesized value, a value JS never had, disappears). The map is
    // cleared first: the ctx is shared across nested/hoisted translations
    // that ran before, and a sibling's same-named verdict must not leak
    // into this body's decl emission.
    {
        let mut ok = ctx.definite_init_ok.borrow_mut();
        ok.clear();
        ok.extend(super::definite_init::bare_definite_inits(body));
        let mut dead = ctx.dead_init_decls.borrow_mut();
        dead.clear();
        dead.extend(super::definite_init::dead_init_decls(body));
        let mut fold = ctx.fold_init_decls.borrow_mut();
        fold.clear();
        fold.extend(crate::rust_translator::stmt::foldable_init_decls(body));
    }

    // B5b: the last meaningful statement, when it is a `return`, lowers
    // to the fn's tail expression (clippy needless_return on the output).
    let out_tail = crate::rust_translator::translate_fn_body_with_tail_ret(
        &body.statements,
        &ctx,
        &mut scope,
        &fields_literal,
    )?;
    out.push_str(&out_tail);

    // B5 pass 2: the fallback tail is skipped whenever the body cannot
    // complete normally (a trailing return, a throw, an if/else whose
    // every arm returns, a terminal try — the old `ends_with_return`
    // check missed everything but a literal trailing return, leaving an
    // unreachable tail on the output). When the body CAN fall through,
    // JS `undefined` is the fallthrough result — now emitted as a TAIL
    // EXPRESSION (clippy needless_return fired on the `return` form).
    // B5 pass 2: three tail states (N48 tail-c) — (a) never falls through
    // and the last meaningful statement is NOT a diverging try/catch: no
    // tail (rustc already sees the divergence); (b) trailing all-diverging
    // try/catch: `unreachable!()` tail (rustc typing for the else-less
    // catch if, E0317; never reached, no lint); (c) falls through: the
    // default value.
    let body_never = crate::rust_translator::stmt::body_never_falls_through(&body.statements);
    let tail_try_diverges = body
        .statements
        .iter()
        .rev()
        .find(|s| {
            !matches!(
                s,
                oxc::ast::ast::Statement::EmptyStatement(_)
                    | oxc::ast::ast::Statement::FunctionDeclaration(_)
            )
        })
        .is_some_and(crate::rust_translator::stmt::try_tail_diverges);
    if tail_try_diverges {
        out.push_str("    unreachable!()\n");
    } else if !body_never {
        if ctx.is_func_entry.get() {
            out.push_str("    Ok(serde_json::Value::Null)\n");
        } else if ctx.js_error_channel.get() {
            // M3: the fell-through route error rides the JsError channel too.
            out.push_str(
                "    Err(js2rust_bridge::JsError::from(\"route fell through without a return (undefined route)\".to_string()))\n",
            );
        } else {
            out.push_str(
                "    Err(\"route fell through without a return (undefined route)\".to_string())\n",
            );
        }
    }

    // P6: translator residual-bind underscore pass — after the full fn text
    // (prelude + hoisted nested fns + body) is assembled. The route fn's own
    // AST is the JS-uses gate, so JS-mirror dead vars (D 类 signals) keep
    // their plain names.
    crate::rust_translator::underscore_residual_binds(&mut out, f, &ctx);

    // 残-bind 收口（#5/#6，routes/37/41）: the entry `extra` Value binding is
    // emitted unconditionally, but a route that only FORWARDS the raw `_extra`
    // string (its host call takes `&str`) never reads the parsed Value. The
    // P6 pass keeps the plain name because the JS AST does use `extra` — it
    // is a genuine JS read that our emission satisfies through `_extra`
    // instead. Rename the dead materialization to a `_`-prefixed name so
    // rustc's unused_variables stays quiet without touching the JS mirror.
    const EXTRA_DECL: &str = "let extra: serde_json::Value = serde_json::from_str(_extra)";
    const EXTRA_DECL_MUT: &str = "let mut extra: serde_json::Value = serde_json::from_str(_extra)";
    if out.contains(EXTRA_DECL) || out.contains(EXTRA_DECL_MUT) {
        let probe = out.replace(EXTRA_DECL, "").replace(EXTRA_DECL_MUT, "");
        // String-aware: `&[K("extra")]` is data, `_extra` tokenizes apart.
        if !crate::rust_translator::body_uses_word_code(&probe, "extra") {
            out = out
                .replace(
                    EXTRA_DECL,
                    "let _extra_json: serde_json::Value = serde_json::from_str(_extra)",
                )
                .replace(
                    EXTRA_DECL_MUT,
                    "let mut _extra_json: serde_json::Value = serde_json::from_str(_extra)",
                );
        }
    }

    Ok(out)
}

fn bind_route_params(
    f: &Function<'_>,
    source: &str,
    ctx: &RouteCtx,
    scope: &mut Scope,
    prelude: &mut String,
) -> Result<(), TranslateError> {
    let items = &f.params.items;
    let param_count = items.len();

    // First param must be an entry-signature parameter — the
    // `[runtime_globals]` entries of `kind = "param"` (e.g. `code`).
    //
    // `async function route({})` (routes/14.js) is the corpus's way of
    // writing "this route reads no argument": destructuring an empty
    // object discards whatever was passed. Accept it — the entry
    // signature still carries `code`, and `code` stays in scope unused.
    let first_ok = items.first().is_some_and(|p| match &p.pattern {
        BindingPattern::ObjectPattern(o) => o.properties.is_empty() && o.rest.is_none(),
        other => other
            .get_identifier_name()
            .is_some_and(|n| crate::runtime_globals::is_param(n.as_str())),
    });
    if !first_ok {
        return Err(TranslateError::unsupported(
            "route_param_name",
            "expected `code` as first param",
        ));
    }
    // `code` is the `&str` entry param — a REFERENCE binding (ref-set):
    // &str-parameter sinks (push_log args, route ctors, the lib facade)
    // pass it bare instead of re-borrowing.
    scope.declare_ref("code", VarKind::Str);
    ctx.param_names.borrow_mut().insert("code".to_string());

    let _: () = match param_count {
        1 => {}
        2 => {
            // Second: `extra` identifier, or destructuring pattern.
            let p2 = &items[1].pattern;
            if let Some(name) = p2.get_identifier_name() {
                if name.as_str() == "extra" {
                    // `extra["k"] = ...` member assignments require mut.
                    let mut_kw = if route_body_has_member_assign(f, "extra") {
                        "mut "
                    } else {
                        ""
                    };
                    prelude.push_str(&format!(
    "    let {mut_kw}extra: serde_json::Value = serde_json::from_str(_extra).unwrap_or(serde_json::Value::Null);\n",
    mut_kw = mut_kw,
    ));
                    scope.declare("extra", VarKind::Extra);
                    ctx.param_names.borrow_mut().insert("extra".to_string());
                } else {
                    return Err(TranslateError::unsupported(
                        "route_param_name",
                        format!("second param `{}` (expected `extra`)", name),
                    ));
                }
            } else if let BindingPattern::ObjectPattern(obj) = &p2 {
                // route(code, {a, b}) — parse extra JSON, extract typed scalars.
                prelude.push_str("    let extra: serde_json::Value = serde_json::from_str(_extra).unwrap_or(serde_json::Value::Null);\n");
                if let Some(BindingRestElement { .. }) = obj.rest.as_deref() {
                    return Err(TranslateError::unsupported(
                        "route_param_rest",
                        "{...rest} destructuring",
                    ));
                }
                // N23g: NESTED destructuring (`data: {numberCard}`,
                // routes/38质检预占) — an inner ObjectPattern binds its
                // own fields through the chained key path
                // (`extra.get("data").get("numberCard")`), typed by the
                // same JSDoc / use-site rules keyed on the INNER name.
                let mut queue: Vec<(Vec<String>, &oxc::ast::ast::ObjectPattern)> =
                    vec![(Vec::new(), obj.as_ref())];
                while let Some((prefix, pat)) = queue.pop() {
                    for bp in pat.properties.iter() {
                        let key = match &bp.key {
                            PropertyKey::StaticIdentifier(id) => id.name.to_string(),
                            _ => continue,
                        };
                        // Nested pattern: descend with the extended path.
                        if let BindingPattern::ObjectPattern(inner) = &bp.value {
                            let mut p = prefix.clone();
                            p.push(key);
                            queue.push((p, inner.as_ref()));
                            continue;
                        }
                        let local = bp
                            .value
                            .get_identifier_name()
                            .map(|n| n.to_string())
                            .unwrap_or_else(|| key.clone());
                        // `local` stays the JS name (scope key + semantic
                        // queries); the emitted binding goes through
                        // `rust_ident` so a JS name colliding with a chain
                        // primitive (`g`, `u`, …) is really renamed.
                        let local_ident = ctx.rust_name(&local);
                        // Unused-mut kill: JS params are routinely reassigned
                        // (`audit_remark = audit_remark || "-"`) — but only
                        // those actually written get `mut` (the reassignment
                        // scan covers route-entry params via
                        // `install_body_hints(params, ..)`).
                        let mut_kw = if ctx.js_mut_needed(&local) {
                            "let mut"
                        } else {
                            "let"
                        };
                        // Chained getter: `extra.get("a").and_then(|v| v.get("b"))`.
                        let getter = if prefix.is_empty() {
                            format!("extra.get({key:?})")
                        } else {
                            let mut g = format!("extra.get({:?})", prefix[0]);
                            for k in prefix.iter().skip(1) {
                                g.push_str(&format!(".and_then(|v| v.get({k:?}))"));
                            }
                            g.push_str(&format!(".and_then(|v| v.get({key:?}))"));
                            g
                        };
                        let ty_jsdoc = jsdoc_param_type(source, &key);
                        // Use-site inference for UN-ANNOTATED destructured
                        // params (87资料完成上传.js `file_list`): when the
                        // body treats the param as an array source —
                        // `(name || []).forEach/map/some/filter/find(...)` —
                        // the runtime value is a JSON array of objects, not
                        // a string. Bind as JsonValue so json_array_source
                        // recognizes the receiver (bare-identifier Shape 3).
                        let infer_arr = route_param_used_as_array(f, &local);
                        let infer_obj = route_param_used_as_object(f, &local);
                        let ty_jsdoc = match ty_jsdoc {
                            None if infer_arr => Some("Object".to_string()),
                            // N34 (routes/191反馈结果): an UN-ANNOTATED param
                            // feeding `Object.keys(name?.field || {})` is a
                            // JSON OBJECT at runtime — bind as JsonValue so
                            // the `name?.field[key]` reads below walk
                            // `.get()` chains instead of the OptStr default.
                            None if infer_obj => Some("Object".to_string()),
                            t => t,
                        };
                        // S2 gray-release: the config's `[typed_entries]`
                        // names this route and THIS binding — deserialize
                        // the JSON sub-object into the generated struct
                        // (Option<Ident>) instead of keeping a dynamic
                        // Value. A missing/ill-typed payload reads None,
                        // matching the old `w(..)` null semantics; member
                        // access is a typed field read (chain's TypedStruct
                        // arm). This branch outranks JSDoc and the use-site
                        // guesses: the spec IS the inference-side type.
                        if let Some(spec) = ctx.typed_entry.as_ref() {
                            if spec.binding == local {
                                prelude.push_str(&format!(
                                    "    {mut_kw} {local}: Option<{ident}> = serde_json::from_value(w({getter})).ok();\n",
                                    mut_kw = mut_kw,
                                    local = local_ident,
                                    ident = spec.ident,
                                    getter = getter,
                                ));
                                scope.declare(
                                    &local,
                                    VarKind::TypedStruct {
                                        ident: spec.ident.clone(),
                                    },
                                );
                                ctx.param_names.borrow_mut().insert(local.clone());
                                continue;
                            }
                        }
                        match ty_jsdoc.as_deref() {
                            Some("boolean") => {
                                prelude.push_str(&format!(
    "    {mut_kw} {local}: bool = {getter}.and_then(|v| v.as_bool()).unwrap_or(false);\n",
    mut_kw = mut_kw, local = local_ident, getter = getter,
    ));
                                scope.declare(&local, VarKind::Bool);
                            }
                            Some("string") => {
                                prelude.push_str(&format!(
                                    "    {mut_kw} {local}: Option<String> = u({getter});\n",
                                    mut_kw = mut_kw,
                                    local = local_ident,
                                    getter = getter,
                                ));
                                scope.declare(&local, VarKind::OptStr);
                            }
                            Some("number") => {
                                prelude.push_str(&format!(
                                    "    {mut_kw} {local}: Option<i64> = un({getter});\n",
                                    mut_kw = mut_kw,
                                    local = local_ident,
                                    getter = getter,
                                ));
                                scope.declare(&local, VarKind::OptNum);
                            }
                            // JSDoc `string[]` — nullable string-array param
                            // (e.g. 101.js `@param {string[]} role_detail`).
                            // `(x || []).includes(s)` reads it null-safely.
                            Some(t) if t == "string[]" || t == "Array<string>" => {
                                prelude.push_str(&format!(
    "    {mut_kw} {local}: Option<Vec<String>> = {getter}.and_then(|v| v.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect());\n",
    mut_kw = mut_kw, local = local_ident, getter = getter,
    ));
                                scope.declare(&local, VarKind::OptStrArr);
                            }
                            // JSDoc `Object` or custom type (e.g.
                            // `{Object} data`, `{AINotifyParams} aiNotifyParams`)
                            // — the param is a JSON sub-object; member access
                            // `data.remark` maps to `.get("remark")...`.
                            // Also catches bare `Object` and `object`.
                            Some(t)
                                if t == "Object"
                                    || t == "object"
                                    || t == "any"
                                    || (t.starts_with(|c: char| c.is_ascii_uppercase())
                                        && t != "String"
                                        && t != "Number"
                                        && t != "Boolean") =>
                            {
                                prelude.push_str(&format!(
                                    "    {mut_kw} {local}: serde_json::Value = w({getter});\n",
                                    mut_kw = mut_kw,
                                    local = local_ident,
                                    getter = getter,
                                ));
                                scope.declare(&local, VarKind::JsonValue);
                            }
                            // `@param extra` (no {type}) — the name was found
                            // in @param but had no type annotation.  Treat as
                            // a JSON sub-object (scalar params are always
                            // annotated with {string}/{number}/{boolean}).
                            Some("") => {
                                prelude.push_str(&format!(
                                    "    {mut_kw} {local}: serde_json::Value = w({getter});\n",
                                    mut_kw = mut_kw,
                                    local = local_ident,
                                    getter = getter,
                                ));
                                scope.declare(&local, VarKind::JsonValue);
                            }
                            _ => {
                                // Unknown/un-annotated: default to OptString.
                                // The destructured extra fields are almost
                                // always strings (operator names, remarks,
                                // route choices).  Treating them as
                                // Option<String> lets `=== "x"` comparisons,
                                // `|| ""` fallbacks, and `${x}` template
                                // interpolation all work correctly.
                                // `mut` only for params the body really
                                // reassigns (e.g. `audit_remark = audit_remark
                                // || "-"`) — the reassignment scan decides.
                                prelude.push_str(&format!(
    "    {mut_kw} {local}: Option<String> = {getter}.and_then(|v| v.as_str()).map(|s| s.to_string());\n",
    mut_kw = mut_kw, local = local_ident, getter = getter,
    ));
                                scope.declare(&local, VarKind::OptStr);
                            }
                        }
                    }
                }
            } else {
                return Err(TranslateError::unsupported(
                    "route_param_form",
                    "second param neither identifier nor destructuring",
                ));
            }
        }
        // N24: `route(code, p2, p3, ..)` — positional scalar params
        // beyond the first (routes/192 `route(code, operator,
        // operator_name)`). The gateway packs every argument after
        // `code` into the SAME kwargs JSON object the destructured
        // `route(code, {a, b})` form reads, so each positional param
        // binds from `extra.get(<name>)`, typed by its JSDoc tag.
        n if n >= 3 => {
            prelude.push_str(
    "    let extra: serde_json::Value = serde_json::from_str(_extra).unwrap_or(serde_json::Value::Null);\n",
    );
            for p in items.iter().skip(1) {
                let Some(name) = p.pattern.get_identifier_name() else {
                    return Err(TranslateError::unsupported(
                        "route_param_form",
                        "positional params beyond `code` must be plain identifiers",
                    ));
                };
                let local_ident = ctx.rust_name(&name);
                // Unused-mut kill: same param rule as the destructured form.
                let mut_kw = if ctx.js_mut_needed(&name) {
                    "let mut"
                } else {
                    "let"
                };
                let getter = format!("extra.get({name:?})");
                match jsdoc_param_type(source, &name).as_deref() {
                    Some("string") => {
                        prelude.push_str(&format!(
                            "    {mut_kw} {local_ident}: Option<String> = u({getter});\n",
                            mut_kw = mut_kw,
                            local_ident = local_ident,
                            getter = getter,
                        ));
                        scope.declare(&name, VarKind::OptStr);
                    }
                    Some("number") => {
                        prelude.push_str(&format!(
                            "    {mut_kw} {local_ident}: Option<i64> = un({getter});\n",
                            mut_kw = mut_kw,
                            local_ident = local_ident,
                            getter = getter,
                        ));
                        scope.declare(&name, VarKind::OptNum);
                    }
                    Some("boolean") => {
                        prelude.push_str(&format!(
    "    {mut_kw} {local_ident}: bool = {getter}.and_then(|v| v.as_bool()).unwrap_or(false);\n",
    mut_kw = mut_kw, local_ident = local_ident, getter = getter,
    ));
                        scope.declare(&name, VarKind::Bool);
                    }
                    _ => {
                        prelude.push_str(&format!(
                            "    {mut_kw} {local_ident}: serde_json::Value = w({getter});\n",
                            mut_kw = mut_kw,
                            local_ident = local_ident,
                            getter = getter,
                        ));
                        scope.declare(&name, VarKind::JsonValue);
                    }
                }
            }
        }
        n => {
            return Err(TranslateError::unsupported(
                "route_param_count",
                format!("{} params", n),
            ));
        }
    };
    Ok(())
}
