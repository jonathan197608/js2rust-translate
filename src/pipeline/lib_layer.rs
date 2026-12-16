// B1 lib layer: LibModule, translate_lib_layer and the per-module emit. Moved verbatim from pipeline.rs.

use std::fs;
use std::path::Path;

use crate::schema_parser::Schema;

use super::*;

// ============================================================================
// lib layer (B1): `[corpus] lib_files` -> gen/js/<module>.rs
// ============================================================================

/// One lib-layer source, translated item by item.
pub struct LibModule {
    pub rel_path: String,
    pub module: String,
    /// Emitted `pub async fn` items (only the ones that translated).
    pub items: Vec<String>,
    /// `(js_name, reason)` for every function that did not translate
    /// (N16: fail-closed — no handwritten fallback backs the lib layer).
    pub failures: Vec<(String, String)>,
}

pub fn translate_lib_layer(
    cfg: &crate::config::TranslateConfig,
    data_dir: &Path,
    config_dir: &Path,
    schema: &Schema,
    symtab: &crate::symbol_table::SymbolTable,
    gate: &crate::type_gate::TypeGate,
) -> Vec<LibModule> {
    use oxc::allocator::Allocator;
    use oxc::ast::ast::{Declaration, Statement};
    use oxc::parser::Parser;
    use oxc::span::SourceType;

    let mut out = Vec::new();
    // B7: every fn that translated this run enters the registry (rust_name
    // -> js module) that drives the call-site prefix fixup.
    let mut translated_entries: Vec<(String, String)> = Vec::new();
    // P3-3a: the boundary struct env, built lazily ONCE from the typing
    // artifact (the build.rs stage order guarantees infer ran first; a
    // missing/unparsable artifact keeps rows on their spelled Value ret —
    // the field table is an opportunity attached only when derivable).
    let mut struct_env_cache: Option<Option<crate::boundary_sig::StructEnv>> = None;
    for rel_path in &cfg.corpus.lib_files {
        let full = data_dir.join(rel_path);
        let Ok(source) = fs::read_to_string(&full) else {
            println!("Lib layer: {} (missing — skipped)", rel_path);
            continue;
        };
        // `js/redis.js` -> `redis`: the module name is the file stem, so the
        // generated path reads `gen::js::redis::redis_set` (the `js::` prefix
        // is the directory). The symbol-table module would add its own `js_`
        // prefix, giving `gen::js::js_redis`.
        let module = rel_path
            .rsplit('/')
            .next()
            .unwrap_or(rel_path)
            .trim_end_matches(".js");
        let module = crate::symbol_table::snake(module);
        let mut translated = LibModule {
            rel_path: rel_path.clone(),
            module,
            items: Vec::new(),
            failures: Vec::new(),
        };

        let allocator = Allocator::default();
        let source_type = SourceType::from_path(rel_path).unwrap_or_default();
        let ret = Parser::new(&allocator, &source, source_type).parse();
        if !ret.diagnostics.is_empty() {
            let first = ret
                .diagnostics
                .first()
                .map(|d| d.to_string())
                .unwrap_or_default();
            println!("Lib layer: {} (parse error: {})", rel_path, first);
            continue;
        }

        let mut names: Vec<String> = Vec::new();
        for stmt in ret.program.body.iter() {
            let fd = match stmt {
                Statement::FunctionDeclaration(fd) => Some(fd),
                Statement::ExportDeclaration(exp) => match &exp.declaration {
                    Declaration::FunctionDeclaration(fd) => Some(fd),
                    _ => None,
                },
                _ => None,
            };
            if let Some(id) = fd.and_then(|f| f.id.as_ref()) {
                names.push(id.name.to_string());
            }
        }
        // M1 type gate: unique_name lookup for this file's fns. lib fns are
        // ordinary symbol-table entries — the same namespace the inference
        // slots carry (slot.owner).
        let names_index: std::collections::HashMap<&str, String> = symtab
            .file(rel_path)
            .map(|fe| {
                fe.fn_indices
                    .iter()
                    .map(|&i| {
                        (
                            symtab.fns[i].js_name.as_str(),
                            symtab.fns[i].unique_name.clone(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();

        for js_name in &names {
            // M1 type gate: a lib fn carrying inference defects is dropped
            // the same way a helper is — it enters `failures`, which the N16
            // cascade then propagates to every sibling/caller that needs it.
            if let Some(unique) = names_index.get(js_name.as_str()) {
                if let Some(reason) = gate.reason_for(unique) {
                    translated.failures.push((js_name.clone(), reason));
                    continue;
                }
            }
            // The row carries both the emitted Rust name and the signature
            // contract (`sig`). A row without `sig` means "this fn is not in
            // the lib layer's scope yet" — a clean skip, not a failure.
            let row = cfg.host.native_functions.iter().find(|f| {
                f.js_name.as_deref() == Some(js_name.as_str()) && f.layer.as_deref() == Some("lib")
            });
            let Some(row) = row else {
                translated
                    .failures
                    .push((js_name.clone(), "no layer=\"lib\" row".to_string()));
                continue;
            };
            let Some(sig_text) = row.sig.as_deref() else {
                translated
                    .failures
                    .push((js_name.clone(), "row has no `sig`".to_string()));
                continue;
            };
            let sig = match crate::rust_translator::lib_fn::parse_sig(&row.rust_name, sig_text) {
                Ok(mut s) => {
                    s.is_async = row.r#async;
                    // P3-3a: attach the boundary struct's field table so the
                    // body translation can emit the struct-literal return.
                    if let crate::rust_translator::env::LibRetKind::Struct { name } = &s.ret_kind {
                        if struct_env_cache.is_none() {
                            // The typing artifact lives beside the CONFIG
                            // (the infer CLI resolves `.temp/sv_typing.json`
                            // against the config's directory — the corpus
                            // data dir is NOT it in this repo's layout).
                            let artifact = config_dir.join(".temp").join("sv_typing.json");
                            let env = Some(artifact).and_then(|p| {
                                std::fs::read(&p).ok().and_then(|raw| {
                                    serde_json::from_slice::<serde_json::Value>(&raw)
                                        .ok()
                                        .map(|v| crate::boundary_sig::StructEnv::from_json(&v))
                                })
                            });
                            struct_env_cache = Some(env);
                        }
                        let fields = struct_env_cache
                            .as_ref()
                            .and_then(|e| e.as_ref())
                            .and_then(|e| e.resolve(name).ok().cloned());
                        match fields {
                            Some(f) => s.ret_struct_fields = Some(f),
                            // S2B: carry the WHY — the incomplete-field
                            // evidence the StructEnv kept, so the log names
                            // the actual blockers instead of guessing.
                            None => {
                                let why = struct_env_cache
                                    .as_ref()
                                    .and_then(|e| e.as_ref())
                                    .and_then(|e| e.resolve(name).err())
                                    .map(|bad| {
                                        bad.iter()
                                            .map(|(f, r)| format!("{f}: {r}"))
                                            .collect::<Vec<_>>()
                                            .join("; ")
                                    })
                                    .unwrap_or_else(|| "struct unknown to the artifact".into());
                                translated.failures.push((
                                    js_name.clone(),
                                    format!(
                                        "boundary struct `{name}` incomplete in the typing \
                                         artifact — {why} — keep a Value ret or fix the \
                                         inference side"
                                    ),
                                ));
                                continue;
                            }
                        }
                    }
                    s
                }
                Err(e) => {
                    translated.failures.push((js_name.clone(), e));
                    continue;
                }
            };
            match crate::rust_translator::lib_fn::translate_lib_fn(
                rel_path,
                &source,
                Some(schema),
                Some(symtab),
                js_name,
                &sig,
                &row.absent_sentinels,
            ) {
                crate::rust_translator::TranslateOutcome::Translated(code) => {
                    translated.items.push(code);
                    translated_entries.push((row.rust_name.clone(), translated.module.clone()));
                }
                crate::rust_translator::TranslateOutcome::Failed(e) => {
                    translated.failures.push((js_name.clone(), e.to_string()));
                }
            }
        }

        let total = translated.items.len() + translated.failures.len();
        println!(
            "Lib layer: {} -> {}/{} fns translated",
            rel_path,
            translated.items.len(),
            total
        );
        for (name, why) in &translated.failures {
            println!("  - {name}: {why}");
        }
        out.push(translated);
    }

    // N16 fail-closed cascade: a translated lib fn whose body still calls a
    // sibling that did NOT translate cannot compile — the handwritten
    // fallback module is gone, so its `lib_emit::<name>` marker would never
    // resolve. Demote every such fn (with the missing dependency named) and
    // repeat until the translated set is stable, so chains demote
    // transitively (A -> B -> C with C untranslated loses A and B).
    loop {
        let translated: std::collections::HashSet<String> = out
            .iter()
            .flat_map(|m| m.items.iter().filter_map(|it| lib_item_rust_name(it)))
            .collect();
        let mut demote: Vec<(usize, String, String)> = Vec::new();
        for (mi, m) in out.iter().enumerate() {
            for item in &m.items {
                let Some(rust) = lib_item_rust_name(item) else {
                    continue;
                };
                if let Some(missing) = first_unresolved_lib_emit(item, &translated) {
                    demote.push((mi, rust, missing));
                }
            }
        }
        if demote.is_empty() {
            break;
        }
        for (mi, rust, missing) in demote {
            let m = &mut out[mi];
            let pos = m
                .items
                .iter()
                .position(|it| lib_item_rust_name(it).as_deref() == Some(rust.as_str()));
            if let Some(pos) = pos {
                m.items.remove(pos);
            }
            let js = cfg
                .host
                .native_functions
                .iter()
                .find(|f| f.rust_name == rust)
                .and_then(|f| f.js_name.clone())
                .unwrap_or_else(|| rust.clone());
            println!("  - {js}: untranslated lib dependency: {missing} (fail-closed)");
            m.failures
                .push((js, format!("untranslated lib dependency: {missing}")));
        }
    }

    crate::host_table::install_translated_libs(
        translated_entries
            .into_iter()
            .map(|(rust, module)| (rust.clone(), module, rust))
            .collect(),
    );
    out
}

/// The Rust fn name of one generated lib item: the first `pub fn` /
/// `pub async fn` header. Generated items always start with their doc
/// comment + signature, so this is the fn name, not doc text.
fn lib_item_rust_name(item: &str) -> Option<String> {
    let pos = item
        .find("pub async fn ")
        .map(|p| (p, "pub async fn ".len()))
        .or_else(|| item.find("pub fn ").map(|p| (p, "pub fn ".len())))?;
    let rest = &item[pos.0 + pos.1..];
    let ident: String = rest
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect();
    (!ident.is_empty()).then_some(ident)
}

/// The first `lib_emit::<name>` token in `item` whose `name` is not in
/// `translated` — the missing sibling that fail-closes the fn.
fn first_unresolved_lib_emit(
    item: &str,
    translated: &std::collections::HashSet<String>,
) -> Option<String> {
    let mut rest = item;
    while let Some(pos) = rest.find("lib_emit::") {
        let after = &rest[pos + "lib_emit::".len()..];
        let name: String = after
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if !name.is_empty() && !translated.contains(&name) {
            return Some(name);
        }
        rest = &rest[pos + "lib_emit::".len() + name.len()..];
    }
    None
}

/// Write `gen/js/mod.rs` + one module per lib source, and prune orphans.
pub(in crate::pipeline) fn write_lib_modules(
    modules: &[LibModule],
    output_dir: &str,
    handlers_defs: &std::collections::BTreeSet<String>,
    gen_items: &std::collections::BTreeSet<String>,
    boundary_structs: &[String],
    route_struct_name: &str,
) -> usize {
    let module_dir = format!("{}/js", output_dir);
    fs::create_dir_all(&module_dir).expect("Failed to create lib module dir");
    let module_dir = Path::new(&module_dir);

    let mut mod_rs = String::new();
    mod_rs.push_str("// AUTO-GENERATED - corpus lib layer (`data/js`) handlers.\n");
    mod_rs.push_str("// One module per `[corpus] lib_files` source. These items keep the\n");
    mod_rs.push_str("// signatures the handwritten fns expose (the `sig` of their\n");
    mod_rs.push_str("// `[[host.native_functions]]` row), so call sites marshal the same\n");
    mod_rs.push_str("// argument shapes whether the target is generated or handwritten.\n\n");

    let mut emitted: std::collections::HashSet<String> = std::collections::HashSet::new();
    for m in modules {
        if m.items.is_empty() {
            continue;
        }
        // A source named `async.js` yields module `async` — a Rust strict
        // keyword. The `pub mod`/`pub use` lines take the raw-identifier
        // spelling (`r#async`); the FILE keeps the plain stem (`async.rs`),
        // which is what `mod r#async;` resolves to.
        let mod_token = if crate::rust_translator::expr::rust_ident_is_keyword(&m.module) {
            format!("r#{}", m.module)
        } else {
            m.module.clone()
        };
        mod_rs.push_str(&format!("pub mod {mod_token}; // {}\n", m.rel_path));
        mod_rs.push_str(&format!("pub use {mod_token}::*;\n"));
        emitted.insert(format!("{}.rs", m.module));

        let body = crate::host_table::switch_lib_emit_ctx(&m.items.join("\n"), Some(&m.module));
        let imports = explicit_handler_imports(
            &body,
            handlers_defs,
            gen_items,
            boundary_structs,
            false,
            route_struct_name,
        );
        let file_body = format!(
            "// source: {}\n// AUTO-GENERATED from the JS source above — DO NOT EDIT.\n{}\n{}",
            m.rel_path, imports, body
        );
        fs::write(module_dir.join(format!("{}.rs", m.module)), file_body)
            .expect("Failed to write lib module");
    }
    fs::write(module_dir.join("mod.rs"), &mod_rs).expect("Failed to write lib mod.rs");

    // Same orphan rule as the per-source handler modules: only files that
    // carry our header are removed, so a hand-added file survives.
    if let Ok(entries) = fs::read_dir(module_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if name == "mod.rs" || !name.ends_with(".rs") || emitted.contains(name) {
                continue;
            }
            let Ok(head) = fs::read_to_string(&path) else {
                continue;
            };
            if head.starts_with("// source: ") {
                let _ = fs::remove_file(&path);
            }
        }
    }
    emitted.len()
}
