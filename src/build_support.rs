//! build_support.rs — the incremental codegen driver for a corpus crate's
//! `build.rs` (P4, decision 1 + 10).
//!
//! The generated corpus artifacts live in the project's output dir (committed
//! to git). This driver keeps them fresh:
//!
//! 1. Fingerprint every codegen input — `js2rust.toml`, the whole corpus root
//!    (`data/**`, including the schema and host-lib JS), the project prelude
//!    overlay and `src/fallback.rs` — with FNV-1a over sorted
//!    (path, content) pairs.
//! 2. Skip regeneration entirely when the fingerprint matches
//!    `.temp/.gen_fingerprint.json` (mtime-stable products → no rustc rework; an
//!    empty-change `cargo build` stays a no-op for the generated graph).
//! 3. On drift, run the full [`crate::translate_all_with_base`] pipeline and
//!    fail the build loudly on any translation error.
//! 4. Translator content is part of the SAME fingerprint: the vendored
//!    translator tree (resolved through the corpus crate's own `js2rust` path
//!    dependency in `Cargo.toml`) contributes every source file to the hash,
//!    so a `git subtree pull` that changes the emitter regenerates the
//!    products instead of leaving them stale. `src/gen/` is no longer tracked
//!    by git, so regeneration is silent by design; the old fail-loud
//!    translator-drift guard is retired.

use crate::config::TranslateConfig;
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

/// Produce the projection layer (`src/gen/types.rs`) from the JS query
/// selections + schema.
///
/// The stage-B inference seeds its struct registry from this file, so a build
/// must write it BEFORE running `xtranslate infer`; on a fresh checkout
/// nothing has produced it yet and inference would solve a degraded graph.
/// The content depends only on the corpus JS and the schema, so the artifact
/// is deterministic and safe to rewrite every build.
pub fn refresh_projection_types(manifest_dir: &Path) -> Result<PathBuf, String> {
    let config_path = manifest_dir.join("js2rust.toml");
    let cfg =
        TranslateConfig::load(&config_path).map_err(|e| format!("js2rust.toml load error: {e}"))?;
    crate::pipeline::write_projection_types(&cfg, manifest_dir)
}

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
    let cfg = TranslateConfig::load(&config_path)
        .unwrap_or_else(|e| panic!("build.rs: js2rust.toml load error: {e}"));

    // ---- Collect corpus input files ---------------------------------------
    // Corpus root walk covers JS sources, host-lib JS and the GraphQL schema
    // (everything the pipeline reads under the corpus root); js2rust.toml
    // itself and the handwritten leftover module join the same input set.
    let corpus_root = cfg.resolve(manifest_dir, &cfg.corpus.root);
    if corpus_root.exists() {
        println!("cargo:rerun-if-changed={}", corpus_root.display());
    }
    let corpus_files = corpus_input_files(&cfg, manifest_dir);
    for f in &corpus_files {
        println!("cargo:rerun-if-changed={}", f.display());
    }
    let mut inputs = input_map(manifest_dir, &corpus_files);

    // ---- Translator content joins the fingerprint --------------------------
    // The vendored emitter is part of the same input set: a translator change
    // must regenerate the (untracked) products. Watch entries are emitted
    // first so cargo re-runs this driver even for files outside the corpus
    // tree.
    if let Some(troot) = translator_root(manifest_dir) {
        let (dirs, files) = walk_translator(&troot);
        for p in dirs.iter().chain(files.iter()) {
            println!("cargo:rerun-if-changed={}", p.display());
        }
        for (k, v) in input_map(&troot, &files) {
            inputs.insert(format!("__translator__/{k}"), v);
        }
    }

    // ---- Fingerprint compare ------------------------------------------------
    // Stored in the package's `.temp/` scratch dir (gitignored), not the
    // package root: it is a build cache, not a project file.
    let fp_path = manifest_dir.join(".temp").join(".gen_fingerprint.json");
    let current = fingerprint(&inputs);
    let corpus_fresh = fs::read_to_string(&fp_path)
        .ok()
        .is_some_and(|prev| prev.trim() == current);

    if corpus_fresh {
        // Fresh: leave the generated dir untouched so rustc sees stable
        // mtimes.
        return;
    }

    // ---- Regenerate -----------------------------------------------------------
    eprintln!("build.rs: codegen inputs changed — regenerating ...");
    // The type gate is the inference artifact's `type_gate` section: build.rs
    // runs `xtranslate infer` before this driver, so the facts (and the defect
    // list) are on disk — no cross-crate hook is needed.
    let typing_path = manifest_dir.join(".temp").join("sv_typing.json");
    let gate = crate::type_gate::TypeGate::from_typing_json(&typing_path).unwrap_or_else(|e| {
        panic!(
            "build.rs: type facts unavailable ({e}) — build.rs must run \
             `cargo_xtranslate::infer::run(Cli::for_build(..))` before the driver"
        )
    });
    if gate.mode.is_strict() && !gate.defects.is_empty() {
        panic!("build.rs: {}", gate.strict_refusal());
    }
    let report = crate::translate_all_with_infer_type(&cfg, manifest_dir, &gate)
        .unwrap_or_else(|e| panic!("build.rs: codegen FAILED (fix the error and rebuild):\n{e}"));
    eprintln!(
        "build.rs: codegen ok — {} routes, {} funcs, rust {} / dropped {}",
        report.dispatch_routes, report.dispatch_funcs, report.rust_translated, report.untranslated
    );
    // D-7: loose CI reports the distance to zero defects instead of refusing.
    if gate.defects.is_empty() {
        eprintln!("build.rs: type gate ({}) — 0 defects", gate.mode_label());
    } else {
        eprintln!(
            "build.rs: type gate ({}) — {} function(s) / {} defect slot(s), target 0; see docs/CORPUS_REPAIR_TICKET.md",
            gate.mode_label(),
            gate.defects.len(),
            gate.total_defects()
        );
    }

    persist_fingerprints(&fp_path, &current);
}

/// Persist the post-codegen fingerprints after a successful regeneration.
/// Both roads that count as "accepted codegen" call this — the build.rs auto
/// path above and the manual `xtranslate codegen` CLI.
///
/// Fails (returning the reason) instead of panicking: a caller may be the
/// CLI, where a fingerprint hiccup after a successful codegen must not
/// abort the process.
pub fn note_codegen_fresh(manifest_dir: &Path) -> Result<(), String> {
    let config_path = manifest_dir.join("js2rust.toml");
    let cfg = TranslateConfig::load(&config_path)
        .map_err(|e| format!("load {}: {e}", config_path.display()))?;
    let corpus_files = corpus_input_files(&cfg, manifest_dir);
    let mut inputs = input_map(manifest_dir, &corpus_files);
    if let Some(troot) = translator_root(manifest_dir) {
        let (_dirs, files) = walk_translator(&troot);
        for (k, v) in input_map(&troot, &files) {
            inputs.insert(format!("__translator__/{k}"), v);
        }
    }
    let fp_path = manifest_dir.join(".temp").join(".gen_fingerprint.json");
    persist_fingerprints_result(&fp_path, &fingerprint(&inputs))
}

/// The corpus-side codegen inputs (absolute, sorted, deduplicated): every
/// file under the configured corpus root, plus `js2rust.toml` itself and the
/// optional handwritten `src/fallback.rs` leftover module.
fn corpus_input_files(cfg: &TranslateConfig, manifest_dir: &Path) -> Vec<PathBuf> {
    let mut files = vec![manifest_dir.join("js2rust.toml")];
    let corpus_root = cfg.resolve(manifest_dir, &cfg.corpus.root);
    if corpus_root.exists() {
        files.extend(walk_inputs(&corpus_root));
    }
    let fallback = manifest_dir.join("src/fallback.rs");
    if let Ok(meta) = fs::metadata(&fallback) {
        if meta.is_file() {
            files.push(fallback);
        }
    }
    files.sort();
    files.dedup();
    files
}

/// Locate the vendored translator tree this corpus builds against, through
/// the corpus crate's own `js2rust` (build-)dependency path declaration.
///
/// Returns None when no path dependency exists (synthetic fixtures,
/// registry-based projects) or the target lacks the translator layout —
/// in those setups the drift guard stays disarmed by design.
fn translator_root(manifest_dir: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(manifest_dir.join("Cargo.toml")).ok()?;
    let table = text.parse::<toml::Table>().ok()?;
    let rel = ["build-dependencies", "dependencies"]
        .into_iter()
        .find_map(|section| {
            table
                .get(section)?
                .get("js2rust")?
                .get("path")?
                .as_str()
                .map(str::to_string)
        })?;
    let root = lexical_abs(&manifest_dir.join(rel));
    root.join("src/rust_translator").is_dir().then_some(root)
}

/// Lexically resolve `.`/`..` in a path (no filesystem access). The vendored
/// path dep reads `../../tools/js2rust-translate`; normalizing keeps the
/// guard messages and hashes free of literal `..` fragments. Leading `..`
/// components (the CLI `--config js2rust.toml` runs with a relative base
/// dir) are preserved verbatim — dropping them would point the guard at a
/// nonexistent tree.
fn lexical_abs(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => match out.components().next_back() {
                Some(std::path::Component::Normal(_)) => {
                    out.pop();
                }
                _ => out.push(".."),
            },
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Walk the translator tree, pruning the build caches (`target/`, `.temp/`,
/// `.git/`) so their churn never re-triggers this driver. Returns
/// (directories, files), both sorted; the directories matter for the
/// rerun-if-changed watches (cargo's dir watch is non-recursive, so a new
/// file inside a subdirectory must be caught via the parent dir mtime).
fn walk_translator(root: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    const PRUNED: [&str; 3] = ["target", ".temp", ".git"];
    let mut dirs = vec![root.to_path_buf()];
    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(e) => e,
            Err(_) => continue,
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                let name = p.file_name().map(|n| n.to_string_lossy().to_string());
                if name.as_deref().is_some_and(|n| PRUNED.contains(&n)) {
                    continue;
                }
                dirs.push(p.clone());
                stack.push(p);
            } else {
                files.push(p);
            }
        }
    }
    dirs.sort();
    files.sort();
    (dirs, files)
}

/// (relative path → bytes) for hashing, keyed against `base` — the corpus
/// set keys against the manifest dir, the translator set against the
/// translator root; the distinct bases keep the two namespaces apart.
fn input_map(base: &Path, files: &[PathBuf]) -> BTreeMap<String, Vec<u8>> {
    let mut map = BTreeMap::new();
    for f in files {
        let rel = f
            .strip_prefix(base)
            .unwrap_or(f)
            .to_string_lossy()
            .to_string();
        let bytes = fs::read(f).unwrap_or_else(|e| panic!("read {}: {e}", f.display()));
        map.insert(rel, bytes);
    }
    map
}

fn persist_fingerprints(fp_path: &Path, corpus_hash: &str) {
    if let Some(dir) = fp_path.parent() {
        fs::create_dir_all(dir).expect("create .temp dir");
    }
    fs::write(fp_path, corpus_hash).expect("write .gen_fingerprint.json");
}

fn persist_fingerprints_result(fp_path: &Path, corpus_hash: &str) -> Result<(), String> {
    if let Some(dir) = fp_path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    }
    fs::write(fp_path, corpus_hash).map_err(|e| format!("write {}: {e}", fp_path.display()))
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

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("js2rust_bs_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn touch(root: &Path, rel: &str, body: &str) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().expect("non-root rel path")).unwrap();
        fs::write(p, body).unwrap();
    }

    #[test]
    fn translator_root_resolves_the_path_dep_and_requires_the_marker() {
        let d = scratch("root_resolve");
        // build-dependencies resolves; the marker dir must exist.
        touch(
            &d,
            "corpus/Cargo.toml",
            "[build-dependencies]\njs2rust = { path = \"../translator\" }\n",
        );
        touch(&d, "translator/src/rust_translator/lib.rs", "// marker\n");
        assert_eq!(
            translator_root(&d.join("corpus")),
            Some(d.join("translator"))
        );

        // Same layout via [dependencies] still resolves.
        touch(
            &d,
            "corpus_deps/Cargo.toml",
            "[dependencies]\njs2rust = { path = \"../translator\" }\n",
        );
        assert_eq!(
            translator_root(&d.join("corpus_deps")),
            Some(d.join("translator"))
        );

        // Path dep WITHOUT the translator marker dir -> disarmed.
        touch(
            &d,
            "corpus_bare/Cargo.toml",
            "[build-dependencies]\njs2rust = { path = \"../not_a_translator\" }\n",
        );
        touch(&d, "not_a_translator/Cargo.toml", "");
        assert_eq!(translator_root(&d.join("corpus_bare")), None);

        // No js2rust path dep at all -> disarmed.
        touch(
            &d,
            "corpus_plain/Cargo.toml",
            "[dependencies]\ntoml = \"0.8\"\n",
        );
        assert_eq!(translator_root(&d.join("corpus_plain")), None);

        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn translator_walk_prunes_build_caches() {
        let d = scratch("walk");
        let root = d.join("translator");
        touch(&root, "src/rust_translator/lib.rs", "// x");
        touch(&root, "src/lib.rs", "// y");
        touch(&root, "main.rs", "// z");
        touch(&root, "target/debug/foo.rs", "// build cache");
        touch(&root, ".temp/notes.txt", "build cache");
        let (dirs, files) = walk_translator(&root);
        assert!(files.contains(&root.join("src/lib.rs")));
        assert!(files.contains(&root.join("main.rs")));
        assert!(
            !files.iter().any(|f| f.ends_with("target/debug/foo.rs")),
            "target/ must be pruned: {files:?}"
        );
        assert!(
            !files.iter().any(|f| f.ends_with(".temp/notes.txt")),
            ".temp/ must be pruned: {files:?}"
        );
        assert!(dirs.contains(&root.join("src/rust_translator")));
        assert!(
            !dirs.iter().any(|p| p.ends_with("target")),
            "target/ dir must be pruned from the watch list: {dirs:?}"
        );

        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn translator_hash_is_stable_and_drift_sensitive() {
        let d = scratch("hash");
        let root = d.join("translator");
        touch(&root, "src/rust_translator/lib.rs", "marker\n");
        touch(&root, "src/lib.rs", "a\n");
        let (_dirs, files) = walk_translator(&root);
        let h1 = fingerprint(&input_map(&root, &files));
        let h2 = fingerprint(&input_map(&root, &files));
        assert_eq!(h1, h2, "hash of identical trees must be identical");

        touch(&root, "src/lib.rs", "b\n");
        let (_d2, f2) = walk_translator(&root);
        assert_ne!(
            h1,
            fingerprint(&input_map(&root, &f2)),
            "a content change must flip the translator hash"
        );

        // A file added in a subdirectory changes the hash too (the dir watch
        // catches it; the content hash seals it).
        touch(&root, "src/new_dir/extra.rs", "c\n");
        let (_d3, f3) = walk_translator(&root);
        assert_ne!(h1, fingerprint(&input_map(&root, &f3)));

        let _ = fs::remove_dir_all(&d);
    }

    #[test]
    fn lexical_abs_preserves_leading_relative_parents() {
        // The CLI may run with a relative base dir; the corpus dep path then
        // starts with `..` — those MUST survive normalization (the guard
        // otherwise points at a nonexistent tree and disarms silently).
        let fwd = |p: &Path| lexical_abs(p).to_string_lossy().replace('\\', "/");
        assert_eq!(
            fwd(Path::new("../../tools/js2rust-translate")),
            "../../tools/js2rust-translate"
        );
        // A consumable `..` (after a normal component) collapses.
        assert_eq!(fwd(Path::new("corpus/../translator")), "translator");
        // Collapse inside a longer path (prefix-agnostic: the leading "D:"
        // is a prefix on Windows and a normal component elsewhere — both
        // resolve "b/.." away).
        assert_eq!(fwd(Path::new("D:/a/b/../c")), "D:/a/c");
    }
}
