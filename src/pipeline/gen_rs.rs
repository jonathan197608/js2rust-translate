// gen.rs generation: ctor token helpers and the token-stream builders. Moved verbatim from pipeline.rs.

use std::collections::HashMap;

use crate::config::CorpusConfig;
use crate::host_table::gen_host_trait;

use super::*;

/// Per-ctor field initializer for one Route field inside a generated
/// constructor, as a token stream (`name: expr`). Fields whose semantics
/// don't apply default to `None` (extra fields must be `Option<...>`).
/// Ctor bodies mirror the original JS constructors.
///
/// Every value that is really project data — the suspend/success route
/// values, the ms→stored-unit divisor, the default delay, the field types —
/// comes from `[route_struct]` (`dom`), so a project that stores its delay in
/// milliseconds, or numbers its routes differently, only edits the config.
fn ctor_field_tokens(
    ctor: &str,
    f: &crate::config::RouteField,
    dom: &crate::route_ctors::RouteDomain,
) -> proc_macro2::TokenStream {
    let name = quote::format_ident!("{}", f.name);
    let suspend = dom.suspend_route.to_string();
    let success = dom.success_route.to_string();
    let divisor = dom.ms_to_unit_divisor;
    let dtype = dom.delay_field_type.as_str();
    // `new_msg`'s delay is the default delay expressed in the stored unit.
    let default_delay_units = if divisor == 0 {
        0
    } else {
        dom.default_delay_ms / divisor
    };
    let expr_src: String = match ctor {
        "new_route" => match f.semantics.as_str() {
            "route" => "route".to_string(),
            "remark" => "remark".to_string(),
            "keep_flags" => "Some(keep_flags)".to_string(),
            _ => "None".to_string(),
        },
        "new_msg" => match f.semantics.as_str() {
            "route" => suspend,
            "msg" => "Some(msg.to_string())".to_string(),
            "delay" => format!("Some({default_delay_units})"),
            _ => "None".to_string(),
        },
        "new_success" => match f.semantics.as_str() {
            "route" => success,
            "msg" => "Some(msg.to_string())".to_string(),
            "delay" => format!("Some((delay_ms / {divisor}) as {dtype})"),
            _ => "None".to_string(),
        },
        "new_delay" => match f.semantics.as_str() {
            "route" => suspend,
            "delay" => format!("Some((actual / {divisor}) as {dtype})"),
            _ => "None".to_string(),
        },
        "new_msg_and_delay" => match f.semantics.as_str() {
            "route" => suspend,
            "msg" => "Some(msg.to_string())".to_string(),
            "delay" => format!("Some((delay_ms / {divisor}) as {dtype})"),
            _ => "None".to_string(),
        },
        _ => "None".to_string(),
    };
    let expr: syn::Expr = syn::parse_str(&expr_src)
        .unwrap_or_else(|e| panic!("ctor `{ctor}` field `{}` expr `{expr_src}`: {e}", f.name));
    // A field bound to the SAME-NAMED parameter (`route: route` /
    // `remark: remark` in new_route) uses the shorthand — the spelled-out
    // form trips clippy redundant_field_names on the generated output.
    if expr_src == f.name {
        quote::quote! { #name }
    } else {
        quote::quote! { #name: #expr }
    }
}

/// Field-initializer token streams for a whole constructor body.
fn ctor_body_tokens(
    ctor: &str,
    fields: &[crate::config::RouteField],
    dom: &crate::route_ctors::RouteDomain,
) -> Vec<proc_macro2::TokenStream> {
    fields
        .iter()
        .map(|f| ctor_field_tokens(ctor, f, dom))
        .collect()
}

/// Generate `output/gen.rs` — the public API of the compiled route handlers.
///
/// C2a: the file is built as token streams (quote) and pretty-printed with
/// prettyplease — a syntax error is impossible by construction, and the
/// generator reads declaratively. Layout is owned by the pretty-printer;
/// explanatory text rides on items as doc comments (`///`), while the file
/// banner and the `Host` trait (whose per-fn section comments cannot live in
/// an AST) stay plain text spliced between the two pretty-printed halves.
#[allow(clippy::too_many_arguments)]
pub(in crate::pipeline) fn generate_gen_rs(
    corpus: &CorpusConfig,
    has_lib_mappings: bool,
    has_fallback: bool,
    // `[corpus] lib_files` is non-empty: `gen/js/` exists, so gen.rs must
    // declare it. Keyed on the CONFIG (not on translation success) so the
    // generated tree stays deterministic when one function regresses.
    has_lib_modules: bool,
    route_struct: &crate::config::RouteStructConfig,
    host_fns: &[crate::host_table::NativeFn],
    translated_files: &[PassingFile],
    translated_bodies: &HashMap<String, String>,
    rust_helper_dispatch: &[(String, String)],
    handlers_defs: &std::collections::BTreeSet<String>,
    js_error_channel: bool,
) -> String {
    // NOTE: lint suppression for this file lives on the `pub mod gen`
    // declaration emitted by `js2rust_bridge!` (js2rust-bridge-macro), not
    // here: gen.rs is `include!`d, and inner attributes are rejected there.

    let (route_ident, route_struct_tokens) = gen_route_struct_tokens(route_struct);

    // --- Per-source handler re-exports (dispatch references them by short name) ---
    let reexports: Vec<proc_macro2::TokenStream> = translated_files
        .iter()
        .filter_map(|file| {
            let fn_name = file.entry_fn_name.clone();
            if !translated_bodies.contains_key(&fn_name) {
                return None;
            }
            let module = corpus.module_of(&file.rel_path).unwrap_or("routes");
            let module_path: syn::Path = syn::parse_str(module)
                .unwrap_or_else(|e| panic!("handler module path `{module}`: {e}"));
            let fn_ident = quote::format_ident!("{}", fn_name);
            Some(quote::quote! { pub use #module_path::#fn_ident; })
        })
        .collect();

    // --- Route dispatch by name ---
    let route_arms: Vec<proc_macro2::TokenStream> = translated_files
        .iter()
        .filter(|f| !corpus.is_func(&f.rel_path))
        .map(|f| {
            let name_lit = proc_macro2::Literal::string(&f.route_name);
            let handler = quote::format_ident!("{}", f.entry_fn_name);
            quote::quote! {
                #name_lit => { let r = #handler(code, extra, host).await?; Ok(Some(r)) }
            }
        })
        .collect();
    let run_route = quote::quote! {
        /// Execute a route by name (the original JS file name without .js).
        ///
        /// This is the main entry point. The original project's `continue_order()`
        /// calls this after determining the route name from `(status, route)` match.
        ///
        /// # Arguments
        /// * `name` - Route name (JS file name without .js), e.g. "104"
        /// * `code` - Order/business code string
        /// * `extra` - JSON string of extra parameters (the `extra` object from JS)
        /// * `host` - Host implementation providing async functions
        ///
        /// Returns `Ok(None)` if the route name is not compiled (caller should surface an error).
        pub async fn run_route_by_name(
            name: &str,
            code: &str,
            extra: &str,
            host: &dyn Host,
        ) -> Result<Option<#route_ident>, String> {
            match name {
                #(#route_arms)*
                _ => Ok(None), // Not compiled — caller surfaces an explicit error
            }
        }
    };

    // --- Func dispatch entry point (only when func/ files exist) ---
    let func_files: Vec<&PassingFile> = translated_files
        .iter()
        .filter(|f| corpus.is_func(&f.rel_path))
        .collect();
    let func_dispatch = if func_files.is_empty() {
        quote::quote! {}
    } else {
        let arms: Vec<proc_macro2::TokenStream> = func_files
            .iter()
            .map(|f| {
                let name_lit = proc_macro2::Literal::string(&f.route_name);
                let handler = quote::format_ident!("{}", f.entry_fn_name);
                quote::quote! {
                    #name_lit => { let r = #handler(req, host).await?; Ok(Some(r)) }
                }
            })
            .collect();
        quote::quote! {
            /// Execute a func/ handler by name (the original JS file name without .js).
            ///
            /// Func handlers take a single `req: &str` (JSON) and return
            /// `serde_json::Value`, matching the `Host::func_script` contract.
            /// Returns `Ok(None)` if the func name is not compiled (caller falls
            /// back to the GraphQL func_script mutation).
            pub async fn run_func_by_name(
                name: &str,
                req: &str,
                host: &dyn Host,
            ) -> Result<Option<serde_json::Value>, String> {
                match name {
                    #(#arms)*
                    _ => Ok(None), // Not compiled — caller falls back to func_script mutation
                }
            }
        }
    };

    // --- Handwritten shared helpers re-export (no glob — C1) ---
    let handlers_use = if handlers_defs.is_empty() {
        quote::quote! {}
    } else {
        let names = handlers_defs.iter().map(|n| quote::format_ident!("{}", n));
        quote::quote! {
            /// Explicit re-export of the handwritten shared helpers (no glob — C1).
            pub use handlers::{#(#names),*};
        }
    };

    // --- Rust helper dispatch (stranded-helper wiring) ---
    // `has_rust_helper` is a pure token-stream fn. `run_rust_fn`'s match arms
    // are emitted as text instead: prettyplease wraps each
    // `Some(module::helper_..(host, args).await)` chain across 8+ lines
    // (100-col budget), destroying the one-arm-per-line data-table shape
    // reviewers scan. The arms are structured strings — no syntax risk.
    let has_rust_helper_fn = if rust_helper_dispatch.is_empty() {
        quote::quote! {}
    } else {
        let names: Vec<proc_macro2::Literal> = rust_helper_dispatch
            .iter()
            .map(|(u, _)| proc_macro2::Literal::string(u))
            .collect();
        quote::quote! {
            /// True when `name` is a Rust-translated helper (fast pre-check so
            /// the Host impl can dispatch without cloning the args).
            pub fn has_rust_helper(name: &str) -> bool {
                matches!(name, #(#names)|*)
            }
        }
    };
    let run_rust_fn_text = if rust_helper_dispatch.is_empty() {
        String::new()
    } else {
        let mut s = String::from(
            "\n/// Dispatch to a Rust-translated helper by unique_name.\n\
             pub async fn run_rust_fn(\n\
             \x20   name: &str,\n\
             \x20   args: Vec<serde_json::Value>,\n\
             \x20   host: &dyn Host,\n\
             ) -> Option<Result<serde_json::Value, String>> {\n\
             \x20   match name {\n",
        );
        for (unique, qualifier) in rust_helper_dispatch {
            let mut call = format!("{}::helper_{}(host, args).await", qualifier, unique);
            if js_error_channel {
                // M3: translated helpers ride the JsError channel; this
                // dispatcher stays the Host `Result<_, String>` contract,
                // so the arm normalizes back (Message renders bare — the
                // S2 bridge is lossless).
                call.push_str(".map_err(String::from)");
            }
            s.push_str(&format!("        {:?} => Some({}),\n", unique, call));
        }
        s.push_str("        _ => None,\n    }\n}\n");
        s
    };

    let has_func_handlers = translated_files.iter().any(|f| corpus.is_func(&f.rel_path));
    let func_mod = if has_func_handlers {
        quote::quote! { pub mod func; }
    } else {
        quote::quote! {}
    };
    let js_mod = if has_lib_modules {
        quote::quote! { pub mod js; }
    } else {
        quote::quote! {}
    };

    // Handwritten leftover module (B7): lib fns the translator could not
    // carry stay in `src/fallback.rs` (formerly `corpus_lib.rs`); its string
    // helpers (`to_str` / `escape_str`) are re-exported here so the bare
    // helper-kind call sites keep resolving. Mounted only when the corpus
    // actually keeps the file.
    let corpus_lib_mod = if has_lib_mappings && has_fallback {
        quote::quote! {
            /// Handwritten lib fns the Rust tier could not translate
            /// (`src/fallback.rs`): every fn here has a named blocker in the
            /// fn-tier report. The translator emits `fallback::f(..)` for
            /// their call sites; the rest of the lib layer resolves through
            /// `js::<mod>::f(..)` directly.
            #[path = "../fallback.rs"]
            pub mod fallback;
            pub use fallback::{escape_str, to_str};
        }
    } else {
        quote::quote! {}
    };

    // Part A: module layout + re-exports + Route struct + constants.
    // (The Host trait text is spliced after this half.)
    let js_error_reexport = if js_error_channel {
        quote::quote! {
            /// M3 emission channel: the error type every route/func/helper
            /// answers with (re-exported for the macro-path modules).
            pub use js2rust_bridge::JsError;
        }
    } else {
        quote::quote! {}
    };
    let tokens_a = quote::quote! {
        pub mod types;
        pub mod dispatch;
        /// Per-source route handler modules (one .rs per translated JS file).
        /// Grouped by the JS source subdirectory: output/routes, output/func,
        /// output/js. Each module re-exports its handler fn via `pub use` below.
        pub mod routes;
        #func_mod
        #js_mod
        #corpus_lib_mod

        pub use types::*;
        pub use dispatch::*;
        #(#reexports)*

        use serde::{Deserialize, Serialize};
        /// JS coercion helpers for the Host value boundary: a `serde_json::Value`
        /// narrowed to the static type the local was declared with. Only the
        /// symbols generated code actually resolves are re-exported.
        ///
        /// The JSON chain primitives (`g`/`go`/`gm`/`u`/`un`/`ut`/`j`/`w`) and
        /// the literal builders (`o`/`sv`) are re-exported here as well as
        /// imported per generated file: the `#[route]`/`#[func]` macro path
        /// emits one standalone module whose only import from this crate is
        /// `pub use super::gen::*`, so anything a handler body can name has to
        /// be reachable through `gen`.
        pub use js2rust_bridge::host_bridge::{
            g, go, gm, j, json_to_js_bool, json_to_js_float, json_to_js_int,
            json_to_js_opt_int, json_to_js_opt_string, json_to_js_string,
            json_to_js_string_vec, json_to_js_value_vec, o, sv, u, un, ut, w,
        };
        pub use js2rust_bridge::host_bridge::S::{K, X};

        // M3: `JsError` is the emission-channel error type; the `#[route]`/
        // `#[func]` macro modules reach every name through `gen::*`, so the
        // type must be exported here. Legacy channel: not needed (and the
        // output stays byte-identical).
        #js_error_reexport

        #route_struct_tokens
    };

    // Part B: pure helpers + entry points + real modules + rust dispatch.
    let tokens_b = gen_tokens_b(run_route, func_dispatch, handlers_use, has_rust_helper_fn);

    let file_a: syn::File =
        syn::parse2(tokens_a).expect("gen.rs part A template must be valid Rust");
    let file_b: syn::File =
        syn::parse2(tokens_b).expect("gen.rs part B template must be valid Rust");

    let header = concat!(
        "// ============================================================================\n",
        "// AUTO-GENERATED — DO NOT EDIT\n",
        "// Generated by js2rust codegen (C2a: gen.rs built via quote + prettyplease)\n",
        "// Public API for the generated graph module.\n",
        "//\n",
        "// Public API of the compiled Rust route handlers.\n",
        "//\n",
        "// Integration point: `src/run.rs::continue_order()` calls\n",
        "// `gen::run_route_by_name(name, code, extra, host)`. If the route name\n",
        "// is not compiled (dropped at codegen time because neither tier could\n",
        "// translate it), run_route_by_name returns an error.\n",
        "// ============================================================================\n\n",
    );
    format!(
        "{header}{}\n{}{}{}",
        prettyplease::unparse(&file_a),
        gen_host_trait(host_fns, &route_struct.name),
        prettyplease::unparse(&file_b),
        run_rust_fn_text,
    )
}

fn gen_route_struct_tokens(
    route_struct: &crate::config::RouteStructConfig,
) -> (proc_macro2::Ident, proc_macro2::TokenStream) {
    // --- Route struct fields (doc + type from [[route_struct.fields]]) ---
    let route_fields: Vec<proc_macro2::TokenStream> = route_struct
        .fields
        .iter()
        .map(|f| {
            let name = quote::format_ident!("{}", f.name);
            let ty: syn::Type = syn::parse_str(&f.r#type)
                .unwrap_or_else(|e| panic!("Route field `{}` type `{}`: {e}", f.name, f.r#type));
            let doc = format!(" {}", f.doc);
            quote::quote! {
                #[doc = #doc]
                pub #name: #ty,
            }
        })
        .collect();

    // --- Route constructors (field tables per ctor semantics) ---
    // The domain constants (route values, ms→unit divisor, delay types) come
    // from `[route_struct]` — the same values the translator narrows to.
    let dom = crate::route_ctors::RouteDomain::from_config(route_struct);
    let new_route_fields = ctor_body_tokens("new_route", &route_struct.fields, &dom);
    let new_msg_fields = ctor_body_tokens("new_msg", &route_struct.fields, &dom);
    let new_success_fields = ctor_body_tokens("new_success", &route_struct.fields, &dom);
    let new_delay_fields = ctor_body_tokens("new_delay", &route_struct.fields, &dom);
    let new_msg_and_delay_fields =
        ctor_body_tokens("new_msg_and_delay", &route_struct.fields, &dom);
    let route_arg_ty: syn::Type = syn::parse_str(&dom.route_field_type).unwrap_or_else(|e| {
        panic!(
            "[route_struct] route_field_type `{}`: {e}",
            dom.route_field_type
        )
    });
    // Parse the literal back through `syn` so it renders bare (`3600000`), not
    // as a suffixed `proc_macro2::Literal` (`3600000i64`).
    let negative_fallback: syn::Expr = syn::parse_str(&dom.negative_delay_fallback_ms.to_string())
        .unwrap_or_else(|e| panic!("negative_delay_fallback_ms: {e}"));

    // The type name is project data (`[route_struct] name`); everything the
    // generator emits for it — the definition, the `impl`, the constructor
    // bodies — renders this ident.
    let route_ident = quote::format_ident!("{}", route_struct.name);
    let route_struct_tokens = quote::quote! {
        /// Result of a route handler execution.
        /// Mirrors the consumer host crate's `Route` struct exactly.
        #[derive(Debug, Clone, Serialize, Deserialize)]
        pub struct #route_ident {
            #(#route_fields)*
        }

        impl #route_ident {
            /// Create a route transition (route >= 0).
            /// Mirrors JS `newRoute(route, remark, keep_flags)`.
            pub fn new_route(route: #route_arg_ty, remark: Option<String>, keep_flags: bool) -> Self {
                #route_ident {
                    #(#new_route_fields,)*
                }
            }

            /// Create a failure message (route = -1, with msg + 1 day delay).
            /// Mirrors JS `newMsg(msg)`.
            pub fn new_msg(msg: &str) -> Self {
                #route_ident {
                    #(#new_msg_fields,)*
                }
            }

            /// Create a success message (route = -2, with msg + delay).
            /// Mirrors JS `newSuccess(msg, delay)`.
            pub fn new_success(msg: &str, delay_ms: i64) -> Self {
                #route_ident {
                    #(#new_success_fields,)*
                }
            }

            /// Create a delay-only result (route = -1, with delay, no msg).
            /// Mirrors JS `newDelay(delay)`.
            pub fn new_delay(delay_ms: i64) -> Self {
                let actual = if delay_ms < 0 { #negative_fallback } else { delay_ms };
                #route_ident {
                    #(#new_delay_fields,)*
                }
            }

            /// Create a failure message with custom delay.
            /// Mirrors JS `newMsgAndDelay(msg, delay)`.
            pub fn new_msg_and_delay(msg: &str, delay_ms: i64) -> Self {
                #route_ident {
                    #(#new_msg_and_delay_fields,)*
                }
            }
        }

        /// Day in milliseconds.
        pub const DAY_MS: i64 = 86400000;
        /// Hour in milliseconds.
        pub const HOUR_MS: i64 = 3600000;
        /// Minute in milliseconds.
        pub const MINUTE_MS: i64 = 60000;
        /// Second in milliseconds.
        pub const SECOND_MS: i64 = 1000;
    };
    (route_ident, route_struct_tokens)
}

fn gen_tokens_b(
    run_route: proc_macro2::TokenStream,
    func_dispatch: proc_macro2::TokenStream,
    handlers_use: proc_macro2::TokenStream,
    has_rust_helper_fn: proc_macro2::TokenStream,
) -> proc_macro2::TokenStream {
    quote::quote! {
        // `to_str` / `escape_str` (sync.js string helpers) live in the
        // corpus-owned `corpus_lib` module and are re-exported in part A.
        //
        // JS global string codecs — thin re-exports of the bridge prelude
        // native fns, so the generated code and the Rust tier share one
        // implementation: the tier lowers free calls to these wrappers
        // (expr.rs).
        //
        // The four codecs differ in fallibility, and that difference is the
        // reason `decodeURIComponent` is lowered from the translator ladder
        // (`expr.rs`) instead of a `[host.call_mappings]` entry: a
        // `kind = "helper"` mapping emits a plain value expression, while JS
        // throws a URIError on a malformed `%` escape. Wrapping the plugin's
        // Result in `Result<String, String>` lets the call site emit `?` and
        // surface the failure as the handler's `Err` — the same observable
        // outcome as the JS throw.

        /// JS global `encodeURIComponent(s)` — percent-encode every UTF-8
        /// byte except `A-Za-z0-9-_.!~*'()`.
        pub fn encode_uri_component(s: &str) -> String {
            js2rust_bridge::prelude_native::encode_uri_component(s)
        }

        /// JS legacy global `escape(s)`.
        pub fn escape(s: &str) -> String {
            js2rust_bridge::prelude_native::escape(s)
        }

        /// JS legacy global `unescape(s)` (`%uXXXX` / `%XX` → Latin-1 code
        /// unit). Corpus idiom: `unescape(encodeURIComponent(s))` reads `s`'s
        /// UTF-8 bytes back one-char-per-byte.
        pub fn unescape(s: &str) -> String {
            js2rust_bridge::prelude_native::unescape(s)
        }

        /// JS global `decodeURIComponent(s)` — inverse of
        /// `encodeURIComponent`. Fallible exactly like JS (URIError on a
        /// malformed escape); call sites are emitted with `?`.
        pub fn decode_uri_component(s: &str) -> Result<String, String> {
            js2rust_bridge::prelude_native::decode_uri_component(s)
        }

        #run_route

        #func_dispatch

        // C1/M1: real modules instead of include! text-paste — rust-analyzer
        // resolves these (jump-to-def, hover, diagnostics) and reviewers see
        // real file boundaries. #[path] resolves relative to gen.rs (output/).
        #[path = "handlers.rs"]
        pub mod handlers;
        #handlers_use

        // Generated runtime module: the NoopHost stub the probe suites use.
        #[path = "runtime.rs"]
        pub mod runtime;

        #has_rust_helper_fn
    }
}
