//! converter-api — build-time translation API for a JavaScript corpus.
//!
//! This is the library a corpus crate pulls in as a **build dependency**. It
//! owns the translation machinery and is deliberately corpus-agnostic: every
//! project-specific datum (host function surface, awaited-call table, module
//! aliases, prelude module name, schema path…) comes from the corpus'
//! `js2rust.toml`. See [`config`] for the schema and [`host_table`] for the
//! host knowledge base.
//!
//! It provides:
//!
//! - [`translate_all`] — the single entry point that scans JS sources,
//!   runs gate checks, and emits the generated Rust module
//!   (`types.rs` / `dispatch.rs` / `gen.rs`) into `OUT_DIR`.
//! - [`TranslateConfig`] — parameterized root so production and tests use
//!   the exact same code path.
//! - [`TranslateReport`] — structured summary of what was generated,
//!   what was translated, and what fell back (gate-fail / translation-fail).
//!
//! The CLI tooling is the vendored `cargo-xtranslate` member and consumes
//! this library - no logic is duplicated. A corpus crate's `build.rs` calls
//! [`build_support::run`] for the incremental regeneration driver.

// Edition 2024 turned `clippy::collapsible_if` into a let-chain nag over most
// of the translator (~175 sites, mechanically foldable but behaviour-neutral).
// The rewrite would dwarf every feature diff without making the emission
// easier to audit, so the lint is silenced once here (the project's convention
// is crate-root allows only). Revisit as a standalone mechanical commit if the
// nested style ever gets in the way.
#![allow(clippy::collapsible_if)]

pub mod boundary_emit;
pub mod boundary_sig;
pub mod build_support;
pub mod callsite_scan;
pub mod config;
pub mod corpus_archive;
pub mod corpus_kinds;
pub mod fn_stats;
pub mod gate;
pub mod host_decl;
pub mod host_table;
pub mod init;
pub mod inline_libraries;
pub mod js_parser;
pub mod naming;
pub mod pipeline;
pub mod projection;
pub mod report;
pub mod route_ctors;
pub mod rule_hits;
pub mod runtime_globals;
pub mod rust_translator;
pub mod schema_parser;
pub mod semantic_survey;
pub mod single_file;
pub mod symbol_table;
pub mod template_builder;
pub mod type_gate;
pub mod verify;

pub use config::{TranslateConfig, TranslateReport};
pub use gate::{FileGateResult, GateChecker};
pub use host_table::switch_lib_emit;
pub use js_parser::JsFileInfo;
pub use pipeline::{
    LibModule, PassingFile, translate_all, translate_all_with_base, translate_all_with_infer_type,
    translate_lib_layer, write_projection_types,
};
pub use projection::{
    ProjectionNode, RustCodegen, Selection, SelectionParser, expand_selection, sanitize_struct_name,
};
pub use report::ScanReport;
pub use rust_translator::{
    TranslateError, TranslateOutcome, handler_fn_name, translate_func_fn, translate_route_fn,
};
pub use schema_parser::{Schema, SchemaParser};
pub use single_file::{SingleFileOutcome, translate_single_file};
pub use symbol_table::{SymbolTable, build as build_symbol_table};
