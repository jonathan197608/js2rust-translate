//! js2rust-bridge-macro — compile-time bridge macros for js2rust.
//!
//! Stages:
//!
//! - **P-A2** — [`bridge!`]: project-level wiring macro. Reads `js2rust.toml`
//!   (the `[output]` section) plus the codegen `manifest.json`, validates
//!   the contract, and expands into the `gen` module tree (`include!` of the
//!   offline codegen output) with an `include_bytes!` dependency-tracking
//!   sentinel so rustc rebuilds when codegen reruns.
//! - **P-A3 (this revision)** — [`func`] / [`route`]: single-file
//!   translation attribute macros. Translate one JS source inside macro
//!   expansion (the same Rust static tier the offline pipeline runs, no
//!   codegen products needed), replace the annotated fn with the translated
//!   handler, and emit sentinels tracking the JS source, the config, and
//!   the GraphQL schema. There is no single-file fallback, so a file the
//!   static tier cannot translate is a compile error — use the
//!   project-level [`bridge!`] for the full corpus.
//!
//! Dependency direction (Cargo requires a DAG):
//!
//! ```text
//! js2rust-bridge-macro ──▶ js2rust   (macro expansion uses the translator)
//!        ▲                       ▲
//!        └──── user crate ───────┘
//! ```
//!
//! This crate may depend on `js2rust`; `js2rust` must never depend on this
//! crate. Generated code references runtime types via
//! `::js2rust_bridge::...` (the dedicated runtime crate).
//!
//! # [`bridge!`] usage
//!
//! ```ignore
//! js2rust_bridge_macro::bridge! { config: "js2rust.toml" };
//! // or simply: js2rust_bridge_macro::bridge! {};
//! //            (defaults to config = "js2rust.toml")
//! ```
//!
//! The `config` path is resolved against `CARGO_MANIFEST_DIR` of the crate
//! invoking the macro. The expanded code is:
//!
//! ```ignore
//! pub mod r#gen { include!(concat!(env!("CARGO_MANIFEST_DIR"), "/<output>/gen.rs" )); }
//! const _: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/<output>/manifest.json"));
//! ```
//!
//! The sentinel makes rustc track `manifest.json`: rerunning the offline
//! codegen (which rewrites the manifest) automatically triggers recompile,
//! closing the classic proc-macro "external file not tracked" gap.

use proc_macro::{TokenStream, TokenTree};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Manifest schema version this macro build understands. Bump in lockstep
/// with pipeline.rs (`manifest.version`) on breaking contract changes.
const MANIFEST_SCHEMA_VERSION: i64 = 1;

/// Default config file name, matching TranslateConfig conventions.
const DEFAULT_CONFIG: &str = "js2rust.toml";

/// Expand `bridge! { config: "<path>"? }`.
///
/// See the crate docs for the wiring semantics. All failures surface as
/// `compile_error!` with an actionable message pointing at the codegen step.
#[proc_macro]
pub fn bridge(input: TokenStream) -> TokenStream {
    let manifest_dir =
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_string()));
    let expanded = match run_bridge(input, &manifest_dir) {
        Ok(code) => code,
        Err(msg) => format!("compile_error!({:?});", msg),
    };
    expanded
        .parse::<TokenStream>()
        .expect("bridge! emitted invalid Rust code — this is a macro bug")
}

/// Full pipeline behind the proc-macro entry (kept out of `bridge` so the
/// proc_macro API boundary stays thin).
fn run_bridge(input: TokenStream, manifest_dir: &Path) -> Result<String, String> {
    let config_rel = parse_args(input)?;
    let (_config_abs, output_dir) = resolve_paths(manifest_dir, &config_rel)?;
    let summary = validate_output(&output_dir)?;
    // The manifest's handler count is a cheap cross-check: an empty corpus
    // (or a codegen run that silently produced nothing) surfaces in debug
    // builds instead of as a confusing dispatch-empty runtime.
    debug_assert!(
        summary.handler_count > 0,
        "bridge!: manifest.json declares 0 handlers — did the codegen run find the corpus?"
    );
    emit_bridge(manifest_dir, &output_dir)
}

// ============================================================================
// bridge! argument parsing (hand-parsed: the grammar is one optional pair).
// ============================================================================

/// Parse `bridge!` args. Grammar: `[ config : "<path>" ]`.
/// Empty input selects [`DEFAULT_CONFIG`]. Anything else is an error.
fn parse_args(input: TokenStream) -> Result<String, String> {
    const USAGE: &str = "supported syntax: bridge! { config: \"js2rust.toml\" } (config optional)";
    let mut config: Option<String> = None;
    let mut it = input.into_iter().peekable();
    while let Some(tok) = it.next() {
        match tok {
            TokenTree::Punct(p) if p.as_char() == ',' => continue,
            TokenTree::Ident(id) => {
                if id.to_string() != "config" {
                    return Err(format!("bridge!: unknown key `{id}` — {USAGE}"));
                }
                match (it.next(), it.next()) {
                    (Some(TokenTree::Punct(c)), Some(TokenTree::Literal(lit)))
                        if c.as_char() == ':' =>
                    {
                        if config.is_some() {
                            return Err(format!("bridge!: duplicate key `config` — {USAGE}"));
                        }
                        config = Some(parse_str_literal(&lit.to_string())?);
                    }
                    _ => {
                        return Err(format!(
                            "bridge!: expected `: \"<path>\"` after `config` — {USAGE}"
                        ));
                    }
                }
            }
            other => {
                return Err(format!("bridge!: unexpected token `{other}` — {USAGE}"));
            }
        }
    }
    Ok(config.unwrap_or_else(|| DEFAULT_CONFIG.to_string()))
}

/// Unquote a plain (non-raw) string literal `"..."`.
fn parse_str_literal(raw: &str) -> Result<String, String> {
    let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return Err(format!(
            "bridge!: config value must be a plain string literal, got `{raw}`"
        ));
    };
    Ok(inner
        .replace("\\\\", "\u{0}")
        .replace("\\\"", "\"")
        .replace('\u{0}', "\\"))
}

// ============================================================================
// Path resolution + contract validation (pure std — unit-testable).
// ============================================================================

/// Resolve the config file and the codegen output directory.
///
/// `config_rel` is relative to the invoking crate's manifest dir. The
/// `[output] dir` value inside the config is relative to the config file's
/// own directory (the js2rust `base_dir` convention); it defaults to
/// `"output"`, matching `TranslateConfig`.
pub(crate) fn resolve_paths(
    manifest_dir: &Path,
    config_rel: &str,
) -> Result<(PathBuf, PathBuf), String> {
    let config_abs = manifest_dir.join(config_rel);
    if !config_abs.is_file() {
        return Err(format!(
            "js2rust config not found: {} (CARGO_MANIFEST_DIR + {config_rel})",
            config_abs.display()
        ));
    }
    let text = std::fs::read_to_string(&config_abs)
        .map_err(|e| format!("read {}: {e}", config_abs.display()))?;
    let tbl: toml::Table =
        toml::from_str(&text).map_err(|e| format!("parse {}: {e}", config_abs.display()))?;
    let out_dir = tbl
        .get("output")
        .and_then(|o| o.get("dir"))
        .and_then(|d| d.as_str())
        .unwrap_or("output")
        .to_string();
    let base_dir = config_abs.parent().unwrap_or(manifest_dir);
    let output_abs = base_dir.join(&out_dir);
    Ok((config_abs, output_abs))
}

/// Summary of a validated manifest.
#[derive(Debug)]
pub(crate) struct ManifestSummary {
    pub handler_count: usize,
}

/// Validate the codegen output: `gen.rs` present, `manifest.json` present,
/// schema version compatible, handler names unique.
pub(crate) fn validate_output(output_dir: &Path) -> Result<ManifestSummary, String> {
    let gen_rs = output_dir.join("gen.rs");
    if !gen_rs.is_file() {
        return Err(format!(
            "codegen output not found: {} — run the codegen step first \
             (e.g. `cargo run --bin codegen` in the js2rust example project, \
             or `js2rust codegen --config <cfg>`)",
            gen_rs.display()
        ));
    }
    let manifest_path = output_dir.join("manifest.json");
    if !manifest_path.is_file() {
        return Err(format!(
            "manifest.json not found: {} — the bridge! contract (schema v{}) \
             is written by the offline codegen; regenerate the output",
            manifest_path.display(),
            MANIFEST_SCHEMA_VERSION
        ));
    }
    let text = std::fs::read_to_string(&manifest_path)
        .map_err(|e| format!("read {}: {e}", manifest_path.display()))?;
    let v: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| format!("parse {}: {e}", manifest_path.display()))?;
    let version = v
        .get("version")
        .and_then(|x| x.as_i64())
        .ok_or_else(|| "manifest.json: missing `version`".to_string())?;
    if version != MANIFEST_SCHEMA_VERSION {
        return Err(format!(
            "manifest schema version {version} is not supported by this \
             bridge macro (expects {MANIFEST_SCHEMA_VERSION}) — update \
             js2rust-bridge-macro or regenerate with a matching js2rust"
        ));
    }
    let handlers = v
        .get("handlers")
        .and_then(|x| x.as_array())
        .ok_or_else(|| "manifest.json: missing `handlers` array".to_string())?;
    let mut seen: HashSet<&str> = HashSet::new();
    for h in handlers {
        let name = h
            .get("handler")
            .and_then(|x| x.as_str())
            .ok_or_else(|| "manifest.json: handler entry missing `handler`".to_string())?;
        if !seen.insert(name) {
            return Err(format!("manifest.json: duplicate handler `{name}`"));
        }
    }
    Ok(ManifestSummary {
        handler_count: handlers.len(),
    })
}

// ============================================================================
// Code emission.
// ============================================================================

/// Emit the wiring module + dependency-tracking sentinel.
///
/// Paths are emitted as `concat!(env!("CARGO_MANIFEST_DIR"), "/...")` when
/// the output dir lives under the invoking crate's manifest dir (portable),
/// or as plain absolute paths otherwise (rare: output outside the crate).
pub(crate) fn emit_bridge(manifest_dir: &Path, output_dir: &Path) -> Result<String, String> {
    let (gen_path, manifest_path) = if let Some(rel) = relative_posix(manifest_dir, output_dir) {
        (
            format!("concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/{}/gen.rs\")", rel),
            format!(
                "concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/{}/manifest.json\")",
                rel
            ),
        )
    } else {
        (
            format!("\"{}\"", to_posix(&output_dir.join("gen.rs"))),
            format!("\"{}\"", to_posix(&output_dir.join("manifest.json"))),
        )
    };
    // No `#[allow]` on the mounted module (user decision 2026-11-08:
    // `clippy::too_many_arguments` stays LIVE as a readability optimization
    // lead, superseding the earlier narrow-allow convention). The
    // translator emits warning-lean code (non_snake_case names are
    // normalized at translation, `unreachable_patterns` is kept live as the
    // arm-ordering regression sentinel), and every residual warning is a
    // tracked finding — the JS-mirror rustc lints (`unused_assignments` /
    // `dead_code` / ...) listed in《JS 代码整改方案》and the documented
    // clippy residuals. Surfacing them keeps `-D warnings` gates honest:
    // they clear when the JS source is fixed and the product regenerated.
    // (An inner `#![allow]` inside gen.rs would not work anyway — it is
    // `include!`d, and inner attributes are rejected there.)
    Ok(format!(
        // `gen` is a reserved keyword in edition 2024. The macro crate itself
        // is edition 2024, and tokens parsed from macro-generated text carry
        // that on their span, so a bare `gen` here poisons EVERY consumer
        // (even edition-2021 ones). `r#gen` is legal in both editions and
        // names the same identifier (`gen::x` references keep working).
        "pub mod r#gen {{ include!({gen_path}); }}\n\
         const _: &[u8] = include_bytes!({manifest_path});\n"
    ))
}

/// Raw spelling of one path segment, for tokens emitted by this crate:
/// `r#gen` for the edition-2024 reserved word, the segment verbatim
/// otherwise (raw is also legal for ordinary names, but the verbatim form
/// keeps generated code greppable).
fn raw_ident(seg: &str) -> String {
    if seg == "gen" {
        "r#gen".to_string()
    } else {
        seg.to_string()
    }
}

/// Output `output` dir as a POSIX-style relative path from `manifest_dir`, or
/// `None` when it is not reachable by `..`-walking (different Windows drive).
fn relative_posix(manifest_dir: &Path, output_dir: &Path) -> Option<String> {
    let base: Vec<_> = manifest_dir.components().collect();
    let target: Vec<_> = output_dir.components().collect();
    if base.is_empty() || target.is_empty() || base[0] != target[0] {
        return None; // different roots (e.g. C: vs D:) — absolute path
    }
    let mut i = 0;
    while i + 1 < base.len() && i + 1 < target.len() && base[i + 1] == target[i + 1] {
        i += 1;
    }
    let mut parts: Vec<String> = Vec::new();
    for _ in (i + 1)..base.len() {
        parts.push("..".to_string());
    }
    for c in &target[i + 1..] {
        parts.push(c.as_os_str().to_string_lossy().to_string());
    }
    Some(parts.join("/"))
}

/// Normalize a path to forward slashes for emission into generated code.
fn to_posix(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

// ============================================================================
// P-A3: single-file translation macros — #[func] / #[route].
// ============================================================================

/// Attribute macro: translate ONE JS source at compile time and replace
/// the annotated fn with the translated handler (P-A3).
///
/// ```ignore
/// #[js2rust_bridge_macro::func(
///     config = "js2rust.toml",        // relative to CARGO_MANIFEST_DIR
///     source = "func/create_sms.js",  // relative to corpus root, required
///     scope = "gen",                  // module providing Host + route struct,
/// )]                                  // default: no scope imports
/// async fn create_sms_stub() {}       // name kept; signature replaced
/// ```
///
/// The stub fn is discarded — only its name, visibility, and docs are kept.
/// The macro runs the same Rust static tier as the offline pipeline and emits
/// a private module (scope imports + regenerated handler + `include_bytes!`
/// sentinels tracking the JS source, the config, and the GraphQL schema),
/// plus a re-export of the handler under the stub's name. Editing the JS
/// source or the schema triggers a rebuild of the generated handler.
#[proc_macro_attribute]
pub fn func(attr: TokenStream, item: TokenStream) -> TokenStream {
    translate_attr("func", attr, item)
}

/// Route flavor of [`func`] (entry `route(code[, extra])`, returns the
/// project's route struct).
#[proc_macro_attribute]
pub fn route(attr: TokenStream, item: TokenStream) -> TokenStream {
    translate_attr("route", attr, item)
}

/// Shared implementation behind #[func] / #[route].
fn translate_attr(kind_hint: &str, attr: TokenStream, item: TokenStream) -> TokenStream {
    let manifest_dir =
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_string()));
    let expanded = match run_translate_attr(kind_hint, attr, item, &manifest_dir) {
        Ok(code) => code,
        Err(msg) => format!("compile_error!({:?});", msg),
    };
    expanded
        .parse::<TokenStream>()
        .expect("#[func]/#[route] emitted invalid Rust code — this is a macro bug")
}

struct FuncArgs {
    config: String,
    source: String,
    scope: Option<String>,
}

/// Parse `#[func(config = "..", source = "..", scope = "..")]`.
fn parse_func_args(kind_hint: &str, attr: TokenStream) -> Result<FuncArgs, String> {
    const USAGE: &str = "supported syntax: #[func(config = \"js2rust.toml\", source = \"func/x.js\", scope = \"gen\"))]";
    let mut config: Option<String> = None;
    let mut source: Option<String> = None;
    let mut scope: Option<String> = None;
    let mut it = attr.into_iter().peekable();
    while let Some(tok) = it.next() {
        match tok {
            TokenTree::Punct(p) if p.as_char() == ',' => continue,
            TokenTree::Ident(id) => {
                let key = id.to_string();
                match (it.next(), it.next()) {
                    (Some(TokenTree::Punct(eq)), Some(TokenTree::Literal(lit)))
                        if eq.as_char() == '=' =>
                    {
                        let value = parse_str_literal(&lit.to_string())?;
                        match key.as_str() {
                            "config" if config.is_none() => config = Some(value),
                            "source" if source.is_none() => source = Some(value),
                            "scope" if scope.is_none() => scope = Some(value),
                            _ => {
                                return Err(format!(
                                    "#[{kind_hint}]: unknown or duplicate key `{key}` — {USAGE}"
                                ));
                            }
                        }
                    }
                    _ => {
                        return Err(format!(
                            "#[{kind_hint}]: expected `= \"<value>\"` after `{key}` — {USAGE}"
                        ));
                    }
                }
            }
            other => {
                return Err(format!(
                    "#[{kind_hint}]: unexpected token `{other}` — {USAGE}"
                ));
            }
        }
    }
    let source = source.ok_or_else(|| format!("#[{kind_hint}]: `source` is required — {USAGE}"))?;
    Ok(FuncArgs {
        config: config.unwrap_or_else(|| DEFAULT_CONFIG.to_string()),
        source,
        scope,
    })
}

fn run_translate_attr(
    kind_hint: &str,
    attr: TokenStream,
    item: TokenStream,
    manifest_dir: &Path,
) -> Result<String, String> {
    use syn::ItemFn;

    let args = parse_func_args(kind_hint, attr)?;

    // Stub fn: name + visibility + docs kept, everything else replaced.
    let stub: ItemFn = syn::parse2(item.into())
        .map_err(|e| format!("#[{kind_hint}]: annotated item must be a fn: {e}"))?;
    let fn_name = stub.sig.ident.to_string();

    // Load config (relative to CARGO_MANIFEST_DIR) and translate the file.
    let config_abs = manifest_dir.join(&args.config);
    if !config_abs.is_file() {
        return Err(format!(
            "#[{kind_hint}]: js2rust config not found: {} (CARGO_MANIFEST_DIR + {})",
            config_abs.display(),
            args.config
        ));
    }
    let cfg = js2rust::TranslateConfig::load(&config_abs)
        .map_err(|e| format!("#[{kind_hint}]: load {}: {e}", config_abs.display()))?;
    let base_dir = config_abs.parent().unwrap_or(manifest_dir).to_path_buf();
    let outcome = js2rust::translate_single_file(&cfg, &base_dir, &args.source)
        .map_err(|e| format!("#[{kind_hint}]: {e}"))?;

    // Dependency-tracking sentinels: JS source + config + GraphQL schema.
    let source_abs = base_dir.join(&cfg.corpus.root).join(&args.source);
    let schema_abs = base_dir.join(&cfg.schema.path);
    let mut sentinels = sentinel_manifest_dir(manifest_dir, &source_abs, "SOURCE");
    sentinels.push_str(&sentinel_manifest_dir(manifest_dir, &config_abs, "CONFIG"));
    sentinels.push_str(&sentinel_manifest_dir(manifest_dir, &schema_abs, "SCHEMA"));
    let scope_import = match &args.scope {
        // `super::` inside the emitted module = the macro call site, where
        // the user's `gen` module (from bridge! or a hand-written mod) lives.
        // Every path segment goes through `raw_ident`: `gen` is a reserved
        // keyword in edition 2024 and macro-crate spans would poison a bare
        // `gen` even for edition-2021 consumers; the raw spelling names the
        // same identifier in every edition (`gen::x` references keep
        // working).
        Some(s) => {
            let path = s.split("::").map(raw_ident).collect::<Vec<_>>().join("::");
            format!(
                "#[allow(unused_imports, unused_qualifications)]\n    pub use super::{path}::*;\n"
            )
        }
        None => String::new(),
    };
    let mod_name = format!("{fn_name}_js2rust_bridge");

    match outcome {
        js2rust::SingleFileOutcome::Rust {
            mut handler_code,
            kind,
        } => {
            // The translator names the fn handler_<struct>; rename to the
            // stub's name (appears exactly once, in the fn header).
            let translator_fn = js2rust::handler_fn_name(&args.source);
            if !handler_code.contains(&translator_fn) {
                return Err(format!(
                    "#[{kind_hint}]: translator output does not declare `{translator_fn}` — macro/version mismatch"
                ));
            }
            handler_code = handler_code.replace(&translator_fn, &fn_name);
            // The translator emits `async fn` (no visibility); the handler
            // is `pub` inside its private module so the re-export works.
            let fn_header = format!("async fn {fn_name}");
            if !handler_code.contains(&fn_header) {
                return Err(format!(
                    "#[{kind_hint}]: translator output fn header `{fn_header}` not found"
                ));
            }
            handler_code = handler_code.replace(&fn_header, &format!("pub async fn {fn_name}"));
            // B7: single-file translation emits the neutral `lib_emit::`
            // marker for lib-layer calls; the macro-expanded module sits
            // under the crate root with `pub use super::gen::*` in scope, so
            // the route-context fixup (`js::<mod>::` / `fallback::`) applies
            // exactly as it does for pipeline-written handler modules.
            handler_code = js2rust::switch_lib_emit(&handler_code);
            let _ = kind; // signature already encodes the kind
            Ok(format!(
                "mod {mod_name} {{\n{scope_import}{sentinels}{handler_code}}}\n\
                 pub use {mod_name}::{fn_name};\n"
            ))
        }
        js2rust::SingleFileOutcome::Untranslated { rust_err } => Err(format!(
            "#[{kind_hint}]: `{}` could not be translated to Rust ({rust_err}). \
             The whole-file fallback tiers are retired, so single-file macro \
             mode has no fallback — use the project-level bridge! with offline \
             codegen instead",
            args.source
        )),
    }
}

/// Emit one `include_bytes!` sentinel const as manifest_dir-relative
/// `concat!(env!(...))` when possible (portable), or as an absolute path
/// otherwise.
fn sentinel_manifest_dir(manifest_dir: &Path, file: &Path, tag: &str) -> String {
    let inc = match relative_posix(manifest_dir, file) {
        Some(rel) => format!("concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/{rel}\")"),
        None => format!("\"{}\"", to_posix(file)),
    };
    format!(
        "    #[allow(dead_code)]\n    const __J2R_SENTINEL_{tag}: &[u8] = include_bytes!({inc});\n"
    )
}

// ============================================================================
// Tests — pure functions only (proc_macro APIs are unavailable in tests).
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_fixture(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "js2rust-bridge-macro-test-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }

    #[test]
    fn resolve_uses_output_dir_from_config() {
        let dir = temp_fixture("resolve_custom");
        let cfg = dir.join("js2rust.toml");
        write(&cfg, "[output]\ndir = \"gen-out\"\n");
        let (_c, out) = resolve_paths(&dir, "js2rust.toml").unwrap();
        assert_eq!(out, dir.join("gen-out"));
    }

    #[test]
    fn resolve_defaults_output_dir_when_section_missing() {
        let dir = temp_fixture("resolve_default");
        write(&dir.join("js2rust.toml"), "[corpus]\nroot = \"data\"\n");
        let (_c, out) = resolve_paths(&dir, "js2rust.toml").unwrap();
        assert_eq!(out, dir.join("output"));
    }

    #[test]
    fn resolve_errs_when_config_missing() {
        let dir = temp_fixture("resolve_missing");
        let err = resolve_paths(&dir, "nope.toml").unwrap_err();
        assert!(err.contains("not found"), "unexpected error: {err}");
    }

    #[test]
    fn resolve_errs_on_broken_toml() {
        let dir = temp_fixture("resolve_broken");
        write(&dir.join("js2rust.toml"), "[[[ not toml");
        let err = resolve_paths(&dir, "js2rust.toml").unwrap_err();
        assert!(err.contains("parse"), "unexpected error: {err}");
    }

    #[test]
    fn validate_accepts_wellformed_output() {
        let dir = temp_fixture("validate_ok");
        write(&dir.join("gen.rs"), "// stub\n");
        let manifest = r#"{
            "version": 1,
            "generator": "js2rust",
            "tiers": { "rust": 1 },
            "handlers": [
                { "source": "routes/51.js", "route_name": "51", "kind": "Route",
                  "tier": "rust", "handler": "handler_route51", "struct_name": "Route51" },
                { "source": "func/x.js", "route_name": "x", "kind": "Func",
                  "tier": "rust", "handler": "handler_funcx", "struct_name": "FuncX" }
            ]
        }"#;
        write(&dir.join("manifest.json"), manifest);
        let summary = validate_output(&dir).unwrap();
        assert_eq!(summary.handler_count, 2);
    }

    #[test]
    fn validate_errs_without_gen_rs() {
        let dir = temp_fixture("validate_no_gen");
        let err = validate_output(&dir).unwrap_err();
        assert!(
            err.contains("codegen output not found"),
            "unexpected: {err}"
        );
    }

    #[test]
    fn validate_errs_without_manifest() {
        let dir = temp_fixture("validate_no_manifest");
        write(&dir.join("gen.rs"), "// stub\n");
        let err = validate_output(&dir).unwrap_err();
        assert!(err.contains("manifest.json not found"), "unexpected: {err}");
    }

    #[test]
    fn validate_rejects_version_mismatch() {
        let dir = temp_fixture("validate_version");
        write(&dir.join("gen.rs"), "// stub\n");
        write(
            &dir.join("manifest.json"),
            r#"{ "version": 99, "handlers": [] }"#,
        );
        let err = validate_output(&dir).unwrap_err();
        assert!(err.contains("version"), "unexpected: {err}");
    }

    #[test]
    fn validate_rejects_duplicate_handlers() {
        let dir = temp_fixture("validate_dupes");
        write(&dir.join("gen.rs"), "// stub\n");
        let manifest = r#"{
            "version": 1,
            "handlers": [
                { "handler": "handler_a" },
                { "handler": "handler_a" }
            ]
        }"#;
        write(&dir.join("manifest.json"), manifest);
        let err = validate_output(&dir).unwrap_err();
        assert!(err.contains("duplicate handler"), "unexpected: {err}");
    }

    #[test]
    fn emit_uses_env_concat_for_in_crate_output() {
        let root = PathBuf::from("/ws/proj");
        let out = root.join("output");
        let code = emit_bridge(&root, &out).unwrap();
        assert!(code.contains("concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/output/gen.rs\"))"));
        assert!(code.contains(
            "include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/output/manifest.json\"))"
        ));
    }

    #[test]
    fn emit_mounts_the_module_with_a_raw_ident() {
        // `gen` is a reserved keyword in edition 2024, and this crate IS
        // edition 2024 — a bare `gen` would poison even edition-2021
        // consumers (the span carries the macro crate's edition).
        let root = PathBuf::from("/ws/proj");
        let out = root.join("output");
        let code = emit_bridge(&root, &out).unwrap();
        assert!(code.contains("pub mod r#gen"), "got: {code}");
        assert!(!code.contains("pub mod gen "));

        // scope paths get the same treatment, every segment.
        assert_eq!(raw_ident("gen"), "r#gen");
        assert_eq!(raw_ident("types"), "types");
    }

    #[test]
    fn emit_escapes_upward_paths() {
        let root = PathBuf::from("/ws/proj/crate");
        let out = PathBuf::from("/ws/proj/out");
        let code = emit_bridge(&root, &out).unwrap();
        assert!(code.contains("\"/../out/gen.rs\""), "got: {code}");
    }

    #[test]
    fn str_literal_unquoting() {
        assert_eq!(
            parse_str_literal("\"js2rust.toml\"").unwrap(),
            "js2rust.toml"
        );
        assert!(parse_str_literal("raw\"x").is_err());
        assert!(parse_str_literal("not_a_literal").is_err());
    }
}
