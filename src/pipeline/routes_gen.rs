// Per-source route module generation plus the pub-item name scan. Moved verbatim from pipeline.rs.

use std::collections::HashMap;
use std::fs;

use super::*;

pub(in crate::pipeline) fn generate_route_modules(
    translated_files: &[PassingFile],
    translated_bodies: &HashMap<String, String>,
    output_dir: &str,
    handlers_defs: &std::collections::BTreeSet<String>,
    gen_items: &std::collections::BTreeSet<String>,
    boundary_structs: &[String],
    route_struct_name: &str,
) -> usize {
    let mut by_subdir: std::collections::BTreeMap<String, Vec<&PassingFile>> =
        std::collections::BTreeMap::new();
    for file in translated_files {
        let sub = file
            .rel_path
            .split('/')
            .next()
            .unwrap_or("routes")
            .to_string();
        by_subdir.entry(sub).or_default().push(file);
    }

    let mut total = 0usize;
    for (sub, files) in &by_subdir {
        let module_dir = format!("{}/{}", output_dir, sub);
        fs::create_dir_all(&module_dir).expect("Failed to create per-source module dir");

        let mut mod_rs = String::new();
        mod_rs.push_str(&format!(
            "// AUTO-GENERATED - per-source route handlers for `{}`.\n",
            sub
        ));
        mod_rs.push_str("// One module per translated JS file. Handlers import the parent\n");
        mod_rs.push_str("// scope EXPLICITLY (C1/M2): the list is computed per file from the\n");
        mod_rs.push_str("// identifier tokens the body uses, resolved against the symbols\n");
        mod_rs.push_str("// codegen actually emits (gen.rs items incl. corpus constants such\n");
        mod_rs.push_str("// as DAY_MS, handlers.rs pub items, bridge/rt fns).\n");
        mod_rs.push_str("//\n");
        mod_rs.push_str("// 1:1 source mapping (S3): each `mod X; // <rel_path>` line names the\n");
        mod_rs.push_str("// JS file the module was translated from; `source_map()` returns the\n");
        mod_rs.push_str("// same table programmatically.\n\n");

        let mut source_map = String::new();
        source_map.push_str("/// 1:1 mapping (S3): generated module -> original JS source path\n");
        source_map.push_str("/// (relative to the corpus data directory).\n");
        source_map.push_str("pub fn source_map() -> &'static [(&'static str, &'static str)] {\n");
        source_map.push_str("    &[\n");

        for file in files {
            let fn_name = file.entry_fn_name.clone();
            let Some(body) = translated_bodies.get(&fn_name) else {
                continue;
            };
            let mod_name = fn_name.clone();
            mod_rs.push_str(&format!(
                "pub(crate) mod {}; // {}\n",
                mod_name, file.rel_path
            ));
            source_map.push_str(&format!(
                "        (\"{}\", \"{}\"),\n",
                mod_name, file.rel_path
            ));
            mod_rs.push_str(&format!("pub use {}::{};\n", mod_name, fn_name));

            let pub_marker = format!("pub async fn {}", fn_name);
            let fn_marker = format!("async fn {}", fn_name);
            let mut pub_body = if body.contains(&pub_marker) {
                body.to_string()
            } else {
                body.replacen(&fn_marker, &pub_marker, 1)
            };
            // B7: route/func bodies sit two modules under `gen`, so a lib
            // call reads `js::<mod>::f` (translated) or `fallback::f`
            // (handwritten leftover).
            pub_body = crate::host_table::switch_lib_emit_ctx(&pub_body, None);
            // C1/M2: explicit per-file imports (no glob). The symbol set is
            // computed from the body's identifier tokens intersected with the
            // exact set codegen emits — corpus-derived constants
            // (DAY_MS/MINUTE_MS/...) included, so neither E0425 nor unused
            // imports occur.
            let imports = explicit_handler_imports(
                &pub_body,
                handlers_defs,
                gen_items,
                boundary_structs,
                sub == "routes",
                route_struct_name,
            );
            let file_body = format!(
                "// source: {}\n// AUTO-GENERATED from the JS source above — DO NOT EDIT.\n{}\n{}",
                file.rel_path, imports, pub_body
            );
            let out_path = format!("{}/{}.rs", module_dir, mod_name);
            fs::write(&out_path, &file_body).expect("Failed to write per-source handler");
            total += 1;
        }
        // Prune orphans: a source that stops translating (a new gate, a new
        // unsupported shape) must not leave its PREVIOUS per-source module on
        // disk. `mod.rs` no longer lists it, so the leftover is dead code that
        // still looks authoritative in diffs, in the `find -type f` md5 check
        // and to anyone reading `gen/`. Only files carrying the generated
        // header are removed; anything hand-added stays.
        let emitted: std::collections::HashSet<String> = files
            .iter()
            .filter(|f| translated_bodies.contains_key(&f.entry_fn_name))
            .map(|f| format!("{}.rs", f.entry_fn_name))
            .collect();
        if let Ok(entries) = fs::read_dir(&module_dir) {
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
        source_map.push_str("    ]\n}\n");
        source_map
            .push_str("\n/// Reverse lookup (M9): JS source path -> generated module name.\n");
        source_map.push_str("pub fn module_of(rel_path: &str) -> Option<&'static str> {\n");
        source_map.push_str(
            "    source_map().iter().find(|(_, src)| *src == rel_path).map(|(m, _)| *m)\n",
        );
        source_map.push_str("}\n");
        mod_rs.push('\n');
        mod_rs.push_str(&source_map);
        let mod_path = format!("{}/mod.rs", module_dir);
        fs::write(&mod_path, &mod_rs).expect("Failed to write per-source mod.rs");
    }
    total
}

/// Parse top-level `pub` item names from the handwritten handlers.rs so
/// gen.rs re-exports them explicitly (no glob).
pub(in crate::pipeline) fn parse_pub_item_names(
    path: &std::path::Path,
) -> std::collections::BTreeSet<String> {
    let Ok(src) = fs::read_to_string(path) else {
        return std::collections::BTreeSet::new();
    };
    let mut names = std::collections::BTreeSet::new();
    for line in src.lines() {
        let t = line.trim_start();
        let Some(rest) = t.strip_prefix("pub ") else {
            continue;
        };
        for kw in ["fn ", "struct ", "enum ", "const ", "static ", "type "] {
            if let Some(r) = rest.strip_prefix(kw) {
                let name: String = r
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                if !name.is_empty() {
                    names.insert(name);
                }
                break;
            }
        }
    }
    names
}
