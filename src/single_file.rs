//! single_file.rs — one-file translation API for the `js2rust-bridge-macro`
//! `#[func]` / `#[route]` macros (P-A3).
//!
//! Translates a single JS source at macro-expansion time with the Rust static
//! tier only, with no cross-file symbol table and no offline codegen products:
//!
//! - **Rust tier** — [`crate::rust_translator::translate_route_fn_with_entry`]
//!   with `symbol_table = None` and `rust_helpers = None`: helper calls
//!   resolve by name through the project `Host::run_fn_dyn` dispatcher
//!   instead of being inlined (no symbol table here, so no helper is known
//!   to be Rust-translated).
//!   The projection struct is available under the same ground-truth rule as
//!   the pipeline (fields declaration expands to a non-empty struct tree).
//! - **Any script tier** — gone: there is no whole-file fallback. A file the
//!   Rust tier cannot translate is reported as
//!   [`SingleFileOutcome::Untranslated`] with the Rust-tier failure reason,
//!   so the macro can surface a clear compile error.

use std::path::Path;

use crate::config::FileKind;
use crate::config::TranslateConfig;
use crate::projection::sanitize_struct_name;
use crate::rust_translator::{TranslateOutcome, translate_route_fn_with_entry};
use crate::{JsFileInfo, SchemaParser, SelectionParser};

/// Tier outcome of translating one JS file.
#[derive(Debug)]
pub enum SingleFileOutcome {
    /// Rust tier: the complete handler fn source.
    ///
    /// Signature by kind:
    /// - `Route`: `async fn handler(code: &str, _extra: &str, host: &dyn Host) -> Result<Route, String>`
    /// - `Func`:  `async fn handler(req: &str, host: &dyn Host) -> Result<serde_json::Value, String>`
    Rust {
        handler_code: String,
        kind: FileKind,
    },
    /// Not translatable: the Rust tier failed and there is no fallback tier
    /// left (§13), so single-file macro mode reports the failure.
    Untranslated { rust_err: String },
}

/// Translate a single JS file (corpus-relative `rel_path`, e.g.
/// `"func/create_sms.js"`) against `cfg` with `base_dir` as the config
/// root (all relative config paths — corpus.root, schema.path — resolve
/// against it).
pub fn translate_single_file(
    cfg: &TranslateConfig,
    base_dir: &Path,
    rel_path: &str,
) -> Result<SingleFileOutcome, String> {
    let kind = cfg.corpus.kind_of(rel_path).ok_or_else(|| {
        format!(
            "source `{rel_path}` is not in a configured corpus kind dir (translate_dirs: {:?})",
            cfg.corpus.translate_dirs
        )
    })?;

    // The host knowledge base is process-wide; install this project's table
    // before translating so the translator queries (`is_host_fn`,
    // `awaited_host_call`) resolve. Idempotent — a crate
    // with several macro call sites installs once.
    let decl_text = cfg.decl_sources(base_dir).map(|s| s.join("\n")).ok();
    crate::host_table::install_from_config(&cfg.host, &cfg.route_struct.name, decl_text.as_deref());
    // `[runtime_globals]` + `[constants]` ride along — same process-wide
    // install, same idempotence.
    crate::runtime_globals::install_from_config(cfg);
    crate::inline_libraries::install_from_config(cfg);
    crate::route_ctors::install_from_config(cfg);
    crate::template_builder::install_from_config(cfg);
    crate::corpus_kinds::install_from_config(&cfg.corpus);

    let source_path = base_dir.join(&cfg.corpus.root).join(rel_path);
    let source = std::fs::read_to_string(&source_path)
        .map_err(|e| format!("read {}: {e}", source_path.display()))?;

    // Schema — loaded the same way as the offline pipeline (required).
    let schema_path = cfg.resolve(base_dir, &cfg.schema.path);
    let schema_content = std::fs::read_to_string(&schema_path)
        .map_err(|e| format!("read schema at {}: {e}", schema_path.display()))?;
    let schema = SchemaParser::parse(&schema_content);

    // B7: install the translated-lib registry for macro mode. The offline
    // pipeline translates `lib_files` before route bodies; single-file
    // translation must do the same so `switch_lib_emit` (applied by the
    // proc macro) lowers `lib_emit::` to the right module. `install` is
    // once-per-process: later macro call sites reuse the first pass, and
    // lib translation is deterministic.
    {
        let data_dir = cfg.resolve(base_dir, &cfg.corpus.root);
        let symtab = crate::symbol_table::build(&cfg.corpus, &data_dir.to_string_lossy());
        // M1: single-file mode is ungated (test/probe path — no corpus-wide
        // inference runs here; the gate is a full-pipeline concern).
        crate::translate_lib_layer(
            cfg,
            &data_dir,
            base_dir,
            &schema,
            &symtab,
            &crate::type_gate::TypeGate::clean(crate::type_gate::InferMode::Loose),
        );
    }

    // Projection struct availability: same ground-truth rule as the
    // pipeline (P5d) — the file declares `const fields` and at least one
    // declaration expands to a non-empty struct tree.
    let info = JsFileInfo::parse(rel_path, &source);
    let has_projection = !info.fields_declarations.is_empty()
        && info.fields_declarations.iter().any(|(_, fs)| {
            let sels = SelectionParser::parse(fs);
            !sels.is_empty()
                && !crate::projection::expand_selection(&sels, &cfg.schema.root_type, &schema)
                    .is_empty()
        });
    let projection_struct = if has_projection {
        Some(sanitize_struct_name(rel_path))
    } else {
        None
    };

    // Single tier: Rust static translation (no symbol table — helper calls
    // resolve by name at runtime, no Rust helper inlining). With the
    // whole-file fallback tiers retired (module header), a file the Rust tier
    // cannot translate has no fallback in macro mode.
    match translate_route_fn_with_entry(
        rel_path,
        &source,
        projection_struct.as_deref(),
        Some(&schema),
        &cfg.entry.route_name,
        None,
        None,
        None,
        None,
        // Single-file mode has no symbol table, so the `[typed_entries]`
        // names (unique fn names) cannot match here — the gray-release list
        // is a codegen-pipeline concept only.
        None,
        // But the M3 emission switch still applies: a single-file export can
        // carry the JsError channel too.
        cfg.emission.js_error_channel,
    ) {
        TranslateOutcome::Translated(handler_code) => {
            Ok(SingleFileOutcome::Rust { handler_code, kind })
        }
        TranslateOutcome::Failed(rust_err) => Ok(SingleFileOutcome::Untranslated {
            rust_err: rust_err.to_string(),
        }),
    }
}
