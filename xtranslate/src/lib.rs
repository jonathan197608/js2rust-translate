//! `cargo xtranslate` — the inference + codegen entry driving JS corpus
//! repair and translation.
//!
//! Layout: one directory per subcommand under `src/` —
//!   * `infer/`   the phase-1 bypass analyzer (former `sv-typing` binary)
//!   * `codegen/` the full offline pipeline (former `js2rust codegen`)
//!   * `init/`    bootstrap / reconcile a js2rust.toml against the corpus
//!   * `survey/`  the S0 corpus syntax census
//!   * `expand/`  dump proc-macro expansions for review
//!
//! The tool is vendored into the corpus project as a git subtree and run in
//! place (`cargo run --manifest-path tools/js2rust-translate/Cargo.toml
//! -p cargo-xtranslate -- xtranslate ...`); it is never published.
//!
//! Usage:
//!   cargo xtranslate infer   --config <cfg> [--stage a|b|ab] [outputs...]
//!   cargo xtranslate codegen --config <cfg>
//!   cargo xtranslate init    --config <cfg> [--write] [--force]
//!   cargo xtranslate survey  --config <cfg> [--out <md>] [--exclude <rel>...]
//!   cargo xtranslate expand  --manifest <Cargo.toml> [--target lib|<bin>|all]
//!   cargo xtranslate version

// Edition 2024 let-chain nag — see the note in the root crate's lib.rs.
#![allow(clippy::collapsible_if)]

pub mod codegen;
pub mod expand;
pub mod infer;
pub mod init;
pub mod survey;

/// The workspace version this tool belongs to (mirrors the root package).
pub fn version() -> String {
    format!("cargo-xtranslate {}", env!("CARGO_PKG_VERSION"))
}
