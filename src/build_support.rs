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
//! 4. Translator drift guard (fail-loud): the vendored translator tree —
//!    located through the corpus crate's own `js2rust` path dependency in
//!    `Cargo.toml` — is fingerprinted into
//!    `.temp/.translator_fingerprint.json`. The corpus fingerprint above
//!    deliberately does NOT include the translator, so a `git subtree pull`
//!    that changes it used to leave stale committed products in place with no
//!    signal at all. The guard closes that hole: a translator content change
//!    without a codegen run in between FAILS the build with the exact
//!    `xtranslate codegen` command to run (the driver must not regenerate
//!    silently here — that would rewrite hundreds of tracked product lines
//!    nobody reviewed). The manual `xtranslate codegen` and this driver's own
//!    corpus-drift regeneration both re-arm the guard via
//!    [`note_codegen_fresh`].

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
    let inputs = input_map(manifest_dir, &corpus_files);

    // ---- Translator drift guard --------------------------------------------
    // Emit the watches FIRST (a panicking build script must still have told
    // cargo what to watch, or a later pull of a non-build-dep translator file
    // would never re-trigger this driver), THEN compare hashes.
    let translator = translator_root(manifest_dir);
    let translator_hash = translator.as_ref().map(|troot| {
        let (dirs, files) = walk_translator(troot);
        for p in dirs.iter().chain(files.iter()) {
            println!("cargo:rerun-if-changed={}", p.display());
        }
        fingerprint(&input_map(troot, &files))
    });

    // ---- Fingerprint compare ------------------------------------------------
    // Stored in the package's `.temp/` scratch dir (gitignored), not the
    // package root: it is a build cache, not a project file.
    let fp_path = manifest_dir.join(".temp").join(".gen_fingerprint.json");
    let translator_fp_path = manifest_dir
        .join(".temp")
        .join(".translator_fingerprint.json");
    let current = fingerprint(&inputs);
    let corpus_fresh = fs::read_to_string(&fp_path)
        .ok()
        .is_some_and(|prev| prev.trim() == current);

    if let (Some(troot), Some(thash)) = (&translator, &translator_hash) {
        match fs::read_to_string(&translator_fp_path) {
            Ok(stored) if stored.trim() == *thash => { /* armed and fresh */ }
            Ok(_) => panic!("{}", translator_drift_message(troot, manifest_dir)),
            Err(_) if corpus_fresh => {
                panic!("{}", translator_baseline_message(troot, manifest_dir))
            }
            // No baseline at all (fresh checkout / wiped .temp): the
            // regeneration below establishes both fingerprints.
            Err(_) => {}
        }
    }

    if corpus_fresh {
        // Fresh: leave the generated dir untouched so rustc sees stable
        // mtimes.
        return;
    }

    // ---- Regenerate -----------------------------------------------------------
    eprintln!("build.rs: codegen inputs changed — regenerating ...");
    let report = crate::translate_all_with_base(&cfg, manifest_dir)
        .unwrap_or_else(|e| panic!("build.rs: codegen FAILED (fix the error and rebuild):\n{e}"));
    eprintln!(
        "build.rs: codegen ok — {} routes, {} funcs, rust {} / dropped {}",
        report.dispatch_routes, report.dispatch_funcs, report.rust_translated, report.untranslated
    );

    persist_fingerprints(
        &fp_path,
        &translator_fp_path,
        &current,
        translator_hash.as_deref(),
    );
}

/// Persist the post-codegen fingerprints after a successful regeneration:
/// the corpus input hash AND the translator content hash. Both roads that
/// count as "accepted codegen" call this — the build.rs auto path above and
/// the manual `xtranslate codegen` CLI.
///
/// Fails (returning the reason) instead of panicking: a caller may be the
/// CLI, where a fingerprint hiccup after a successful codegen must not
/// abort the process.
pub fn note_codegen_fresh(manifest_dir: &Path) -> Result<(), String> {
    let config_path = manifest_dir.join("js2rust.toml");
    let cfg = TranslateConfig::load(&config_path)
        .map_err(|e| format!("load {}: {e}", config_path.display()))?;
    let corpus_files = corpus_input_files(&cfg, manifest_dir);
    let inputs = input_map(manifest_dir, &corpus_files);
    let translator_hash = translator_root(manifest_dir).map(|troot| {
        let (_dirs, files) = walk_translator(&troot);
        fingerprint(&input_map(&troot, &files))
    });
    let fp_path = manifest_dir.join(".temp").join(".gen_fingerprint.json");
    let translator_fp_path = manifest_dir
        .join(".temp")
        .join(".translator_fingerprint.json");
    persist_fingerprints_result(
        &fp_path,
        &translator_fp_path,
        &fingerprint(&inputs),
        translator_hash.as_deref(),
    )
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

fn persist_fingerprints(
    fp_path: &Path,
    translator_fp_path: &Path,
    corpus_hash: &str,
    translator_hash: Option<&str>,
) {
    if let Some(dir) = fp_path.parent() {
        fs::create_dir_all(dir).expect("create .temp dir");
    }
    fs::write(fp_path, corpus_hash).expect("write .gen_fingerprint.json");
    if let Some(h) = translator_hash {
        fs::write(translator_fp_path, h).expect("write .translator_fingerprint.json");
    }
}

fn persist_fingerprints_result(
    fp_path: &Path,
    translator_fp_path: &Path,
    corpus_hash: &str,
    translator_hash: Option<&str>,
) -> Result<(), String> {
    if let Some(dir) = fp_path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("mkdir {}: {e}", dir.display()))?;
    }
    fs::write(fp_path, corpus_hash).map_err(|e| format!("write {}: {e}", fp_path.display()))?;
    if let Some(h) = translator_hash {
        fs::write(translator_fp_path, h)
            .map_err(|e| format!("write {}: {e}", translator_fp_path.display()))?;
    }
    Ok(())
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

fn slash(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

fn codegen_command(troot: &Path, manifest_dir: &Path) -> String {
    format!(
        "cargo run --manifest-path {}/Cargo.toml -q -p cargo-xtranslate -- xtranslate codegen --config {}/js2rust.toml",
        slash(troot),
        slash(manifest_dir)
    )
}

fn translator_drift_message(troot: &Path, manifest_dir: &Path) -> String {
    format!(
        "build.rs: TRANSLATOR DRIFT - the vendored translator sources under \
{root} differ from the last ACCEPTED codegen (a git subtree pull, \
typically). This driver refuses to regenerate silently: an unreviewed \
translator change would rewrite the tracked product files. Run the manual \
codegen, then build again:

    {cmd}

(The codegen run re-arms the fingerprint; this build then proceeds.)",
        root = slash(troot),
        cmd = codegen_command(troot, manifest_dir)
    )
}

fn translator_baseline_message(troot: &Path, manifest_dir: &Path) -> String {
    format!(
        "build.rs: the corpus products are fresh but this checkout has never \
established the translator fingerprint (one-time after upgrading to the \
drift-guard driver). Establish the baseline with one explicit codegen run:

    {cmd}",
        cmd = codegen_command(troot, manifest_dir)
    )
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
