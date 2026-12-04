//! `xtranslate codegen` — run the full offline codegen pipeline for a
//! js2rust project (former `js2rust codegen`): scan → gate → translate →
//! generate + manifest, through `translate_all`.

use clap::Parser;
use std::path::PathBuf;

/// The `codegen` flags (same surface as the former `js2rust codegen`).
#[derive(Parser)]
#[command(
    name = "xtranslate-codegen",
    about = "run the full offline codegen pipeline for a js2rust project"
)]
pub(super) struct Cli {
    /// Path to js2rust.toml (default: ./js2rust.toml).
    #[arg(long, default_value = "js2rust.toml")]
    config: PathBuf,
}

pub fn main_try(rest: &[String]) -> Result<(), String> {
    let cli = Cli::try_parse_from(
        std::iter::once("xtranslate codegen").chain(rest.iter().map(String::as_str)),
    )
    .map_err(|e| e.to_string())?;
    process(&cli.config);
    Ok(())
}

fn process(config: &std::path::Path) {
    let cfg = js2rust::TranslateConfig::load(config).unwrap_or_else(|e| {
        eprintln!("config error: {e}");
        std::process::exit(1);
    });
    // Config-relative paths resolve against the config file's own
    // directory (the js2rust base_dir convention).
    let base_dir = config
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let report = js2rust::translate_all_with_base(&cfg, &base_dir).unwrap_or_else(|e| {
        eprintln!("translate_all error: {e}");
        std::process::exit(1);
    });
    // A manual codegen is the ACCEPTANCE signal for the translator drift
    // guard in `build_support` (and refreshes the corpus fingerprint too, so
    // the next build stays a no-op instead of regenerating again).
    if let Err(warn) = js2rust::build_support::note_codegen_fresh(&base_dir) {
        eprintln!("warning: codegen ok but the fingerprint refresh failed: {warn}");
        eprintln!("         the next build.rs run will regenerate or demand a re-run.");
    }
    println!("\n=== Code Generation Complete ===");
    println!(
        "  Output directory: {}",
        cfg.resolve(&base_dir, &cfg.output.dir).display()
    );
    println!("  types.rs:     {} structs", report.types_structs);
    println!(
        "  dispatch.rs:  {} routes + {} func",
        report.dispatch_routes, report.dispatch_funcs
    );
    println!("  gen.rs:       public API");
    println!("{report}");
}
