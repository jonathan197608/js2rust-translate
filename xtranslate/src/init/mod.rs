//! `xtranslate init` — bootstrap a first-draft js2rust.toml from the
//! corpus, or reconcile an existing one against corpus drift (former
//! `js2rust init`, PLAN_init_jsdoc.md).

use clap::Parser;
use std::path::PathBuf;

/// The `init` flags (same surface as the former `js2rust init`).
#[derive(Parser)]
#[command(
    name = "xtranslate-init",
    about = "bootstrap or reconcile a js2rust.toml against the corpus"
)]
pub(super) struct Cli {
    /// Path to js2rust.toml (default: ./js2rust.toml).
    #[arg(long, default_value = "js2rust.toml")]
    config: PathBuf,
    /// Write results (bootstrap: the draft; reconcile: `# DRAFT:` rows).
    #[arg(long)]
    write: bool,
    /// Bootstrap only: overwrite an existing config.
    #[arg(long)]
    force: bool,
}

pub fn main_try(rest: &[String]) -> Result<(), String> {
    let cli = Cli::try_parse_from(
        std::iter::once("xtranslate init").chain(rest.iter().map(String::as_str)),
    )
    .map_err(|e| e.to_string())?;
    let report = js2rust::init::run(&cli.config, cli.write, cli.force)
        .map_err(|e| format!("init error: {e}"))?;
    println!("{report}");
    Ok(())
}
