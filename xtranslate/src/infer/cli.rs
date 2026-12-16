use std::path::{Path, PathBuf};

use clap::Parser;

/// Every `xtranslate infer` flag — the same surface as the former
/// `sv-typing` binary, so scripts port by renaming the invocation only.
#[derive(Parser)]
#[command(
    name = "xtranslate-infer",
    about = "phase-1 bypass analyzer (no emission)"
)]
pub struct Cli {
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

impl Cli {
    /// The build-time artifact set for a corpus crate: config at the crate
    /// root, type facts under `.temp/`, the four auto-generated docs beside
    /// the corpus's own `docs/`.
    pub fn for_build(manifest_dir: &Path) -> Cli {
        Cli::for_config_path(&manifest_dir.join("js2rust.toml"))
    }

    /// The same artifact set derived from an explicit config path (the CLI
    /// seat): every relative default resolves against the config's dir.
    pub fn for_config_path(config: &Path) -> Cli {
        let base = config
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        Cli {
            config: config.to_path_buf(),
            out: base.join(".temp").join("sv_typing_inventory.json"),
            report: None,
            typing_out: base.join(".temp").join("sv_typing.json"),
            ticket_out: Some(base.join("docs").join("CORPUS_REPAIR_TICKET.md")),
            jsdoc_out: Some(base.join("docs").join("JSDOC_SUGGESTIONS.md")),
            roots_out: Some(base.join("docs").join("SV_TYPING_ROOTS.md")),
            align_out: Some(base.join("docs").join("SV_TYPE_ALIGN.md")),
            types_rs: None,
            stage: "ab".to_string(),
            check: false,
        }
    }
}
