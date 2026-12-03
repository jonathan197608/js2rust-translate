// Shared rustfmt runner (the S5 post-pass helper). Moved verbatim from pipeline.rs.

// ============================================================================
// S5: rustfmt post-pass
// ============================================================================

/// Format the given .rs files with rustfmt (batched spawns). Returns the
/// number of files formatted, or an error message when rustfmt is not
/// installed or a batch fails to parse.
pub(in crate::pipeline) fn run_rustfmt(files: &[std::path::PathBuf]) -> Result<usize, String> {
    if files.is_empty() {
        return Ok(0);
    }
    // Probe once so a missing binary is a clean skip, not 300 failures.
    let probe = std::process::Command::new("rustfmt")
        .arg("--version")
        .output()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                "rustfmt not found in PATH".to_string()
            } else {
                format!("rustfmt spawn failed: {e}")
            }
        })?;
    if !probe.status.success() {
        return Err("rustfmt --version failed".to_string());
    }

    let mut formatted = 0usize;
    for chunk in files.chunks(32) {
        let out = std::process::Command::new("rustfmt")
            .arg("--edition")
            .arg("2021")
            .args(chunk)
            .output()
            .map_err(|e| format!("rustfmt spawn failed: {e}"))?;
        if out.status.success() {
            formatted += chunk.len();
        } else {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let first = stderr.lines().next().unwrap_or("(no stderr)");
            return Err(format!(
                "rustfmt failed on a batch (first file: {}): {}",
                chunk[0].display(),
                first
            ));
        }
    }
    Ok(formatted)
}
