//! `xtranslate expand` — dump the proc-macro expansions of a consumer
//! crate (former `js2rust expand`, C3/M6): the `js2rust_bridge!` /
//! `#[route]` / `#[func]` / `host_reg!` invocations land in
//! `.temp/expanded/` so reviewers can read the generated glue without
//! knowing cargo-expand's flags.

use clap::Parser;
use std::path::PathBuf;
use std::process::Command as StdCommand;

/// The `expand` flags (same surface as the former `js2rust expand`).
#[derive(Parser)]
#[command(
    name = "xtranslate-expand",
    about = "dump proc-macro expansions of a crate to .temp/expanded/"
)]
pub(super) struct Cli {
    /// Path to the consumer crate's Cargo.toml.
    #[arg(long, default_value = "Cargo.toml")]
    manifest: PathBuf,
    /// Expansion target: `lib`, a bin name, or `all`.
    #[arg(long, default_value = "lib")]
    target: String,
}

pub fn main_try(rest: &[String]) -> Result<(), String> {
    let cli = Cli::try_parse_from(
        std::iter::once("xtranslate expand").chain(rest.iter().map(String::as_str)),
    )
    .map_err(|e| e.to_string())?;
    run(&cli.manifest, &cli.target).map_err(|e| format!("expand error: {e}"))
}

/// M6: run `cargo expand` for the crate at `manifest` and write the
/// expansion to `<crate>/.temp/expanded/<target>.rs`.
///
/// `CARGO_TARGET_DIR` is redirected into the crate's own `.temp/` so the
/// nested cargo invocation never contends for the outer target-dir lock
/// (this tool itself typically runs under `cargo run`). Requires
/// `cargo-expand` (install: `cargo install cargo-expand`); on stable
/// toolchains expansion additionally needs a nightly installed (`rustup
/// toolchain install nightly`) — cargo-expand picks it up itself.
fn run(manifest: &std::path::Path, target: &str) -> Result<(), String> {
    let manifest = manifest
        .canonicalize()
        .map_err(|e| format!("manifest {}: {e}", manifest.display()))?;
    let crate_dir = manifest
        .parent()
        .ok_or_else(|| "manifest has no parent directory".to_string())?;
    let expanded_dir = crate_dir.join(".temp").join("expanded");
    std::fs::create_dir_all(&expanded_dir)
        .map_err(|e| format!("create {}: {e}", expanded_dir.display()))?;

    // Probe cargo-expand so a missing tool is a clean message, not stderr soup.
    if StdCommand::new("cargo")
        .args(["expand", "--version"])
        .output()
        .is_err()
    {
        return Err(
            "cargo-expand not found in PATH — install with `cargo install cargo-expand`"
                .to_string(),
        );
    }

    let mut cmd = StdCommand::new("cargo");
    cmd.arg("expand").arg("--manifest-path").arg(&manifest).env(
        "CARGO_TARGET_DIR",
        crate_dir.join(".temp").join("expand-target"),
    );
    match target {
        "lib" => cmd.arg("--lib"),
        "all" => &mut cmd,
        bin => cmd.args(["--bin", bin]),
    };

    println!("cargo expand --target {target} (this can take a minute)...");
    let out = cmd
        .output()
        .map_err(|e| format!("cargo expand spawn failed: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let hint = if stderr.contains("nightly") {
            " (cargo-expand needs a nightly toolchain: `rustup toolchain install nightly`)"
        } else {
            ""
        };
        return Err(format!(
            "cargo expand failed: {}{hint}\n{}",
            out.status,
            stderr.lines().take(10).collect::<Vec<_>>().join("\n")
        ));
    }
    let expanded = String::from_utf8_lossy(&out.stdout);
    if expanded.trim().is_empty() {
        return Err("cargo expand produced no output".to_string());
    }
    let dest = expanded_dir.join(format!("{target}.rs"));
    std::fs::write(&dest, expanded.as_bytes())
        .map_err(|e| format!("write {}: {e}", dest.display()))?;
    println!(
        "M6: macro expansion written to {} ({} lines) — review the js2rust_bridge! / #[route] / #[func] glue there",
        dest.display(),
        expanded.lines().count()
    );
    Ok(())
}
