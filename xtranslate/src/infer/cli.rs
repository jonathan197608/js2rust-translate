use std::path::PathBuf;

use clap::Parser;

/// Every `xtranslate infer` flag — the same surface as the former
/// `sv-typing` binary, so scripts port by renaming the invocation only.
#[derive(Parser)]
#[command(
    name = "xtranslate-infer",
    about = "phase-1 bypass analyzer (no emission)"
)]
pub(crate) struct Cli {
    /// Path to js2rust.toml.
    #[arg(long, default_value = "js2rust.toml")]
    pub(crate) config: PathBuf,
    /// Inventory JSON output path.
    #[arg(long, default_value = ".temp/sv_typing_inventory.json")]
    pub(crate) out: PathBuf,
    /// Human-readable markdown report path (omitted → stdout).
    #[arg(long)]
    pub(crate) report: Option<PathBuf>,
    /// Stage-B solved-types output (phase-1 inference result).
    #[arg(long, default_value = ".temp/sv_typing.json")]
    pub(crate) typing_out: PathBuf,
    /// Markdown repair ticket for the corpus owner (omitted → not written).
    #[arg(long)]
    pub(crate) ticket_out: Option<PathBuf>,
    /// Markdown JSDoc suggestion draft (paste-ready comment blocks). Omitted →
    /// not written. Types come from inference (refill), cross-function evidence
    /// (dotted fields) and — once available — schema projection.
    #[arg(long)]
    pub(crate) jsdoc_out: Option<PathBuf>,
    /// Markdown M2 root-cause report: undetermined slots and defects folded
    /// onto the function/source that caused them (omitted → not written).
    #[arg(long)]
    pub(crate) roots_out: Option<PathBuf>,
    /// Markdown S1 type-alignment report: corpus shapes vs projection
    /// structs (aligned / conflict / new), fail-closed (omitted → not
    /// written).
    #[arg(long)]
    pub(crate) align_out: Option<PathBuf>,
    /// Generated projection structs (`src/gen/types.rs`). Defaults to the
    /// config directory's `src/gen/types.rs`.
    #[arg(long)]
    pub(crate) types_rs: Option<PathBuf>,
    /// Which stages to run: `a`, `b`, or `ab` (default).
    #[arg(long, default_value = "ab")]
    pub(crate) stage: String,
    /// Gate mode: regenerate every artifact, compare against the existing
    /// files and exit non-zero on drift, leaving the originals untouched.
    #[arg(long)]
    pub(crate) check: bool,
}
