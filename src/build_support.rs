//! build_support.rs — the incremental codegen driver for a corpus crate's
//! `build.rs` (P4, decision 1 + 10).
//!
//! The generated corpus artifacts live in the project's output dir (committed
//! to git). This driver keeps them fresh:
//!
//! 1. Fingerprint every codegen input — `js2rust.toml`, the whole corpus root
//!    (`data/**`, including the schema and host-lib JS), the project prelude
//!    overlay and `src/prelude_native.rs` — with FNV-1a over sorted
//!    (path, content) pairs.
//! 2. Skip regeneration entirely when the fingerprint matches
//!    `.temp/.gen_fingerprint.json` (mtime-stable products → no rustc rework; an
//!    empty-change `cargo build` stays a no-op for the generated graph).
//! 3. On drift, run the full [`crate::translate_all_with_base`] pipeline and
//!    fail the build loudly on any translation error.
//!
//! Changes to the `js2rust` crate itself (the translator) are NOT tracked: a
//! translator change that should re-shape the corpus products requires a
//! manual `js2rust codegen` or deleting `.temp/.gen_fingerprint.json` — the offline
//! codegen command stays the authoritative manual trigger.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::TranslateConfig;

/// Run the driver for the crate whose `build.rs` invoked it
/// (`CARGO_MANIFEST_DIR`). Panics — failing the build — on any error.
pub fn run() {
    let manifest_dir = PathBuf::from(
        env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR is set in build scripts"),
    );
    run_in(&manifest_dir);
}

/// Run the driver against an explicit crate root (tests, tooling, and any
/// caller that is not a build script).
pub fn run_in(manifest_dir: &Path) {
    // build.rs changes always rerun (cargo default); declaring any
    // rerun-if-changed below disables the default whole-package rescan, so
    // every real input must be listed explicitly.
    println!(
        "cargo:rerun-if-changed={}",
        manifest_dir.join("build.rs").display()
    );

    let config_path = manifest_dir.join("js2rust.toml");
    println!("cargo:rerun-if-changed={}", config_path.display());

    let cfg = TranslateConfig::load(&config_path)
        .unwrap_or_else(|e| panic!("build.rs: js2rust.toml load error: {e}"));

    // ---- Collect input files -------------------------------------------------
    // Corpus root walk covers JS sources, host-lib JS and the GraphQL schema
    // (everything the pipeline reads under the corpus root).
    let corpus_root = cfg.resolve(manifest_dir, &cfg.corpus.root);
    let mut inputs: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    if corpus_root.exists() {
        println!("cargo:rerun-if-changed={}", corpus_root.display());
        for entry in walk_inputs(&corpus_root) {
            let rel = entry
                .strip_prefix(manifest_dir)
                .unwrap_or(&entry)
                .to_string_lossy()
                .to_string();
            let bytes =
                fs::read(&entry).unwrap_or_else(|e| panic!("read {}: {e}", entry.display()));
            println!("cargo:rerun-if-changed={}", entry.display());
            inputs.insert(rel, bytes);
        }
    }

    // Config text itself participates in the fingerprint (a comment-only
    // tweak does not change products, but being conservative here is cheap
    // and keeps the file list single-sourced).
    {
        let bytes = fs::read(&config_path).expect("read js2rust.toml");
        inputs.insert("js2rust.toml".to_string(), bytes);
    }

    // Handwritten leftover module (B7: formerly `corpus_lib.rs`; gen.rs
    // mounts it via #[path] when the corpus keeps the file).
    {
        let p = manifest_dir.join("src/fallback.rs");
        println!("cargo:rerun-if-changed={}", p.display());
        if let Ok(bytes) = fs::read(&p) {
            inputs.insert("src/fallback.rs".to_string(), bytes);
        }
    }

    // ---- Fingerprint compare --------------------------------------------------
    // Stored in the package's `.temp/` scratch dir (gitignored), not the
    // package root: it is a build cache, not a project file.
    let fp_path = manifest_dir.join(".temp").join(".gen_fingerprint.json");
    let current = fingerprint(&inputs);
    if let Ok(prev) = fs::read_to_string(&fp_path) {
        if prev.trim() == current {
            // Fresh: leave the generated dir untouched so rustc sees stable
            // mtimes.
            return;
        }
    }

    // ---- Regenerate -----------------------------------------------------------
    eprintln!("build.rs: codegen inputs changed — regenerating ...");
    let report = crate::translate_all_with_base(&cfg, manifest_dir)
        .unwrap_or_else(|e| panic!("build.rs: codegen FAILED (fix the error and rebuild):\n{e}"));
    eprintln!(
        "build.rs: codegen ok — {} routes, {} funcs, rust {} / dropped {}",
        report.dispatch_routes, report.dispatch_funcs, report.rust_translated, report.untranslated
    );

    if let Some(dir) = fp_path.parent() {
        fs::create_dir_all(dir).expect("create .temp dir");
    }
    fs::write(&fp_path, current).expect("write .gen_fingerprint.json");
}

/// Recursive file walk (sorted for a stable fingerprint order).
fn walk_inputs(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

/// FNV-1a 64-bit over the sorted (path, len, content) stream.
fn fingerprint(inputs: &BTreeMap<String, Vec<u8>>) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |bytes: &[u8]| {
        for &b in bytes {
            h ^= b as u64;
            h = h.wrapping_mul(0x1000_0000_01b3);
        }
    };
    for (path, content) in inputs {
        mix(path.as_bytes());
        mix(&(content.len() as u64).to_le_bytes());
        mix(content);
    }
    format!("{h:016x}")
}
