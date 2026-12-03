//! pipeline.rs — the full translate_all pipeline.
//!
//! This module owns the orchestration behind the `js2rust codegen` CLI and a
//! corpus crate's `build.rs`:
//!
//!   1. load schema (SchemaParser)
//!   2. scan JS files (corpus dirs)
//!   3. gate-check every file (GateChecker)
//!   4. translate gate-passing files with the Rust static tier; a file that
//!      cannot be translated is dropped from the dispatch table (there is no
//!      script fallback)
//!   5. generate output: types.rs / dispatch.rs / per-source modules /
//!      gen.rs / runtime.rs
//!   6. return a TranslateReport
//!
//! The host-function knowledge base (Host trait surface, awaited-call
//! semantics and decls) is read from the project's `[host]`
//! config section and installed process-wide before translation starts — see
//! [`crate::host_table`].

mod codegen;
mod corpus;
mod entry;
mod gen_rs;
mod lib_layer;
mod meta;
mod report;
mod routes_gen;
mod rustfmt;
mod syn_scan;

use codegen::*;
use corpus::*;
use gen_rs::*;
use lib_layer::*;
use report::*;
use routes_gen::*;
use rustfmt::*;
use syn_scan::*;

pub use entry::{translate_all, translate_all_with_base};
pub use lib_layer::{LibModule, translate_lib_layer};
pub use meta::{PassingFile, count_route_params, extract_extra_params, extract_route_name};

#[cfg(test)]
mod c1_import_tests {
    use super::*;
    use std::collections::BTreeSet;

    fn set(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn corpus_constants_are_imported_from_identifier_reference() {
        // `5 * MINUTE_MS` is an identifier reference, not a call: the first
        // implementation (call-only scan) missed it and the build failed with
        // E0425 on exactly this shape.
        let body = concat!(
            "pub async fn handler_x(code: &str, host: &dyn Host) -> Result<Route, String> {\n",
            "    if host.diff(&code) > 5 * MINUTE_MS {\n        return Ok(Route::new_delay(3 * DAY_MS));\n    }\n",
            "    Ok(Route::new_route(1, None, false))\n}\n"
        );
        let imports = explicit_handler_imports(
            body,
            &BTreeSet::new(),
            &set(&["MINUTE_MS", "DAY_MS", "to_str"]),
            true,
            "Route",
        );
        assert!(imports.contains("MINUTE_MS"), "{imports}");
        assert!(imports.contains("DAY_MS"), "{imports}");
        assert!(
            imports.contains("Host") && imports.contains("Route"),
            "{imports}"
        );
        assert!(
            !imports.contains("to_str"),
            "unused symbol must not be imported: {imports}"
        );
    }

    #[test]
    fn lifetimes_and_raw_strings_do_not_confuse_the_scan() {
        // `&'static` used to be treated as a char literal, swallowing the rest
        // of the body; raw-string content must not be scanned either.
        let body = concat!(
            "pub async fn handler_x(host: &dyn Host) -> Result<Route, String> {\n    let h: &'static dyn Host = host;\n",
            "    let fields = r#\"foo bar json_to_js_string baz\"#;\n    let x = json_to_js_string(&fields);\n",
            "    Ok(Route::new_route(1, None, false))\n}\n"
        );
        let imports =
            explicit_handler_imports(body, &BTreeSet::new(), &set(&["MINUTE_MS"]), true, "Route");
        assert!(
            imports.contains("use js2rust_bridge::host_bridge::{json_to_js_string};"),
            "{imports}"
        );
        assert!(!imports.contains("MINUTE_MS"), "{imports}");
    }

    #[test]
    fn gen_rs_item_collection() {
        let src = concat!(
            "pub mod types;\npub struct Route { }\npub async fn run_route_by_name(\n    name: &str,\n) {}\n",
            "pub const DAY_MS: i64 = 86400000;\npub fn to_str(raw: &str) -> String {\n    String::new()\n}\n"
        );
        let items = collect_top_level_items(src);
        for n in ["types", "Route", "run_route_by_name", "DAY_MS", "to_str"] {
            assert!(items.contains(n), "missing {n} in {items:?}");
        }
    }
}
