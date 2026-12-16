// C1/M2 source scanning: explicit import derivation, reserved-binding detection, top-level item collection. Moved verbatim from pipeline.rs.

use std::collections::HashMap;

// ============================================================================
// C1/M2: explicit imports for generated per-source handler modules.
//
// A call-only text scan is NOT enough: handler bodies reference
// corpus-derived constants (`5 * MINUTE_MS`, `3 * DAY_MS` — translated out of
// js/sync.js) as plain identifiers, so the first attempt broke the build with
// E0425. The fix has two parts:
//   1. the scan looks at every identifier token (word-boundary), not just
//      `ident(` call sites;
//   2. the candidate symbol set is derived from what codegen actually emits
//      (gen.rs top-level items + handlers.rs pub items + the bridge/rt fn
//      sets below) — the corpus constants are known at codegen time, so the
//      set is exact and no unused import is produced.
// ============================================================================

/// Bridge conversion fns (callable from generated handler bodies).
///
/// Only the `json_to_js_*` half survives: the Host ABI speaks
/// `serde_json::Value` end to end, so there is no `Dynamic` boundary to
/// convert through any more.
///
/// The JSON chain primitives (`g`/`go`/`gm`/`u`/`un`/`ut`/`j`/`w`) are here
/// too: they are single-letter names, imported only when the body mentions
/// them, and `rust_ident` reserves them so no JS binding can shadow one.
const BRIDGE_FNS: &[&str] = &[
    // JSON → the assignment target's static type (JS coercion rules).
    "json_to_js_bool",
    "json_to_js_float",
    "json_to_js_int",
    "json_to_js_opt_int",
    "json_to_js_opt_string",
    "json_to_js_string",
    "json_to_js_string_vec",
    "json_to_js_value_vec",
    // JS StringToNumber (`Number(x)`) — NaN-preserving, see Batch4 #2.
    "str_to_js_number",
    // f64 → Value with JS number identity (integral stays an integer).
    "js_number_value",
    // JSON chain access (`a.b[0].c`): walk + leaf conversion.
    "g",
    "go",
    "gm",
    "u",
    "un",
    "ut",
    "j",
    "w",
    // JSON object construction (`{a: 1, b: 2}`) — see `host_bridge::o`, and
    // the dynamic-leaf serializer it pairs with.
    "o",
    "sv",
];

/// Path-segment variants of `host_bridge::S`, imported as `K(..)` / `X(..)`
/// when a chain literal is present (`use ...::S::{K, X}`).
const CHAIN_SEGMENTS: &[&str] = &["K", "X"];

/// Every value-namespace name the generated file imports from
/// `host_bridge` — cannot be bound by a `let`, `fn` parameter or closure
/// parameter without shadowing the import. Mirrors
/// `rust_translator::expr::RESERVED_VALUES`.
const RESERVED_BINDINGS: &[&str] = &[
    "g", "go", "gm", "u", "un", "ut", "j", "w", "o", "sv", "K", "X",
];

/// First binding in `file` whose name collides with a chain primitive.
struct ReservedBinding {
    hit: Option<String>,
}

impl<'a> syn::visit::Visit<'a> for ReservedBinding {
    fn visit_pat_ident(&mut self, pat: &'a syn::PatIdent) {
        if self.hit.is_none() {
            let name = pat.ident.to_string();
            if RESERVED_BINDINGS.contains(&name.as_str()) {
                self.hit = Some(name);
            }
        }
        syn::visit::visit_pat_ident(self, pat);
    }
}

/// Scan a generated file for a `RESERVED_BINDINGS` name bound anywhere —
/// `let`, `fn` parameter, closure parameter, match arm binding.
pub(in crate::pipeline) fn find_reserved_binding(file: &syn::File) -> Option<String> {
    let mut scan = ReservedBinding { hit: None };
    syn::visit::Visit::visit_file(&mut scan, file);
    scan.hit
}

/// Top-level `pub` item names exposed by the generated gen.rs (parsed back
/// from the emitted text — the emitted text, not a hand-kept list, is the
/// source of truth).
pub(in crate::pipeline) fn collect_top_level_items(
    src: &str,
) -> std::collections::BTreeSet<String> {
    let mut names = std::collections::BTreeSet::new();
    for line in src.lines() {
        let rest = match line.strip_prefix("pub ") {
            Some(r) => r,
            None => continue,
        };
        let rest = rest.strip_prefix("async ").unwrap_or(rest);
        // `pub use path::{a, b};` — re-exports are top-level items too (a
        // per-source module may import them by bare name). Glob re-exports
        // (`pub use types::*;`) contribute nothing. Multi-line brace lists
        // are not handled: the generator keeps short ones on one line.
        if let Some(r) = rest.strip_prefix("use ") {
            if let (Some(open), Some(close)) = (r.find('{'), r.rfind('}')) {
                for name in r[open + 1..close].split(',') {
                    let name = name.trim();
                    if !name.is_empty() {
                        names.insert(name.to_string());
                    }
                }
            }
            continue;
        }
        for kw in [
            "fn ", "struct ", "enum ", "const ", "static ", "type ", "trait ", "mod ",
        ] {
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

/// Drop comments and string/char literals (including raw strings
/// `r#"..."#`) so the scan only sees code.
fn strip_literals(src: &str) -> String {
    let mut code = String::with_capacity(src.len());
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '/' if chars.peek() == Some(&'/') => {
                for c2 in chars.by_ref() {
                    if c2 == '\n' {
                        code.push('\n');
                        break;
                    }
                }
            }
            'r' if chars.peek() == Some(&'#') => {
                // raw string: consume verbatim through the closing `"#`s
                let mut hashes = String::new();
                while chars.peek() == Some(&'#') {
                    hashes.push('#');
                    chars.next();
                }
                if chars.peek() == Some(&'"') {
                    chars.next();
                    let closer = format!("\"{}", hashes);
                    let mut pending = String::new();
                    for c2 in chars.by_ref() {
                        pending.push(c2);
                        if pending.ends_with(&closer) {
                            break;
                        }
                    }
                }
            }
            '"' => {
                while let Some(c2) = chars.next() {
                    if c2 == '\\' {
                        chars.next();
                    } else if c2 == '"' {
                        break;
                    }
                }
            }
            '\'' => {
                // Only a real char literal (`'x'`, `'\\n'`) may be skipped: a
                // lifetime (`&'static dyn Host`) also starts with `'`, and
                // consuming to the next `'` would swallow whole statements.
                let mut probe = chars.clone();
                let is_char_literal = matches!(
                    (probe.next(), probe.next()),
                    (Some('\\'), _) | (Some(_), Some('\''))
                );
                if is_char_literal {
                    while let Some(c2) = chars.next() {
                        if c2 == '\\' {
                            chars.next();
                        } else if c2 == '\'' {
                            break;
                        }
                    }
                } else {
                    code.push('\'');
                }
            }
            _ => code.push(c),
        }
    }
    code
}

/// Every identifier token in `code` (word-boundary), so constants referenced
/// as `5 * MINUTE_MS` are found alongside `foo(...)` calls.
fn identifier_tokens(code: &str) -> std::collections::BTreeSet<String> {
    let mut tokens = std::collections::BTreeSet::new();
    let mut cur = String::new();
    for c in code.chars() {
        if c.is_alphanumeric() || c == '_' {
            cur.push(c);
        } else if !cur.is_empty() {
            tokens.insert(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        tokens.insert(cur);
    }
    tokens
}

/// Compute the explicit `use` lines for one per-source handler module.
pub(in crate::pipeline) fn explicit_handler_imports(
    body: &str,
    handlers_defs: &std::collections::BTreeSet<String>,
    gen_items: &std::collections::BTreeSet<String>,
    boundary_structs: &[String],
    is_route: bool,
    route_struct_name: &str,
) -> String {
    // literals first: the identifier scan must not see words that only
    // appear inside strings (`format!("{}")`, raw strings) or comments.
    let code = strip_literals(body);
    let tokens = identifier_tokens(&code);

    // gen scope: Host always (handler signature), the route struct for route
    // files AND any body that mentions it (N16: lib fns may return the route
    // struct), plus every gen.rs item the body actually mentions.
    //
    // A NON-route module (js libs, plain funcs) names a gen.rs top-level
    // item either as a PATH root (`js::pay::f(..)`, `Route::new_route(..)`)
    // or as a BARE CALL (`unescape(..)`, `encode_uri_component(..)` — the
    // gen.rs globals are plain fns). A bare `tokens.contains(name)` match
    // also fires on a LOCAL BINDING of the same name (`routes: &Value` in
    // js/logistics.js shadowed the `routes` module and produced an unused
    // import); a binding never appears as `name::` or `name(`, so the two
    // shapes below are the reliable signals there. Route files keep the
    // bare-token scan because their bodies call re-exported helpers BARE
    // (`helper_xxx(..)`) AND pass struct names as plain idents in call
    // arguments (`Route::new_route` arms bind `route` locals).
    let gen_name_used = |n: &str| -> bool {
        if is_route {
            tokens.contains(n)
        } else {
            tokens.contains(n)
                && (code.contains(&format!("{}::", n)) || code.contains(&format!("{}(", n)))
        }
    };
    let mut gen_names: Vec<&str> = Vec::new();
    // Route files always need the struct (ctor arms); a non-route lib module
    // needs it only at a PATH root (`Route::new_route(..)`) or a bare
    // constructor call `Route(` (never in the corpus, but harmless to allow).
    if gen_name_used(route_struct_name) {
        gen_names.push(route_struct_name);
    }
    gen_names.push("Host");
    for name in gen_items.iter() {
        let n = name.as_str();
        if n == "Host" || n == route_struct_name || n == "types" {
            continue;
        }
        // `js`/`fallback` are added exactly once by the token scan below —
        // N17a: a route whose body calls `js::<mod>::f(..)` has `js` in
        // gen_items too (it is a gen.rs item), so skipping it here avoids a
        // duplicate `use ...::{js, js}` (E0252) once the file unlocks.
        if n == "js" || n == "fallback" {
            continue;
        }
        if BRIDGE_FNS.contains(&n) || CHAIN_SEGMENTS.contains(&n) {
            continue; // imported from their real home below
        }
        if is_route {
            if tokens.contains(n) {
                gen_names.push(n);
            }
        } else if gen_name_used(n) {
            gen_names.push(n);
        }
    }

    let mut out = String::new();
    // B7: `js::<mod>::f(..)` / `fallback::f(..)` call sites need the module
    // names in scope. `fallback` only exists when the corpus keeps a
    // handwritten module; `js` only when lib files translate. Both are gen.rs
    // top-level modules, imported like any other gen name.
    if tokens.contains("fallback") {
        gen_names.push("fallback");
    }
    if tokens.contains("js") {
        gen_names.push("js");
    }
    out.push_str(&format!(
        "use super::super::{{{}}};\n",
        gen_names.join(", ")
    ));
    if code.contains("types::") {
        out.push_str("use super::super::types;\n");
    }
    // P3-3a: boundary structs (S rows) are emitted AFTER the projection
    // layer in types.rs and are not re-exported by name anywhere else, so a
    // body naming one (sig position or constructor call) imports it
    // straight from the types module.
    // P3-3c-2: the transport P/R names ride the same list (turbofish
    // positions name them just as structurally).
    let boundary_used: Vec<&str> = boundary_structs
        .iter()
        .map(String::as_str)
        .filter(|n| tokens.contains(*n))
        .collect();
    if !boundary_used.is_empty() {
        out.push_str(&format!(
            "use super::super::types::{{{}}};\n",
            boundary_used.join(", ")
        ));
    }
    // S2: a gray-released typed entry carries `Result<T, JsError>`; the type
    // itself (not a host_bridge path segment) needs its own use line.
    if code.contains("JsError") {
        out.push_str("use js2rust_bridge::JsError;\n");
    }
    let handler_used: Vec<&str> = handlers_defs
        .iter()
        .map(|s| s.as_str())
        .filter(|n| tokens.contains(*n))
        .collect();
    if !handler_used.is_empty() {
        out.push_str(&format!(
            "use super::super::handlers::{{{}}};\n",
            handler_used.join(", ")
        ));
    }
    let bridge_used: Vec<&str> = BRIDGE_FNS
        .iter()
        .copied()
        .filter(|n| tokens.contains(*n))
        .collect();
    if !bridge_used.is_empty() {
        out.push_str(&format!(
            "use js2rust_bridge::host_bridge::{{{}}};\n",
            bridge_used.join(", ")
        ));
    }
    // Chain path segments travel as `K(..)` / `X(..)`, never bare, so their
    // presence is exactly "this body builds a path literal". Import only the
    // segments the body actually uses — most files build field paths only
    // and would otherwise trip `unused import: X`.
    let chain_used: Vec<&str> = CHAIN_SEGMENTS
        .iter()
        .copied()
        .filter(|n| tokens.contains(*n))
        .collect();
    if !chain_used.is_empty() {
        out.push_str(&format!(
            "use js2rust_bridge::host_bridge::S::{{{}}};\n",
            chain_used.join(", ")
        ));
    }
    out
}

/// P5a: append a file's Rust-translated local helpers to its handler
/// module body. Direct callees live next to their caller in the same
/// per-source module — no cross-module reference, no by-name hop.
pub(in crate::pipeline) fn append_local_helpers(
    body: &mut String,
    rel_path: &str,
    symtab: &crate::symbol_table::SymbolTable,
    rust_helper_code: &HashMap<String, String>,
) {
    let Some(file_entry) = symtab.file(rel_path) else {
        return;
    };
    for &fidx in &file_entry.fn_indices {
        let fsym = &symtab.fns[fidx];
        if fsym.is_entry {
            continue;
        }
        if let Some(code) = rust_helper_code.get(&fsym.unique_name) {
            body.push('\n');
            body.push_str(code);
        }
    }
}
