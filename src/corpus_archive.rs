// -*- coding: utf-8 -*-
//! Corpus auto-restore from the sibling `<root>.zip` archive.
//!
//! Since 2026-11-15 the project corpus lives in the repository as a single
//! `data.zip` while the `data/` directory itself is local-only (gitignored).
//! The codegen pipeline (and the survey/init helpers that also read the
//! corpus) calls [`ensure_corpus_dir`] before touching the corpus root: when
//! the directory is missing or holds no `.js` file, the sibling
//! `<root>.zip` is extracted in place, so a fresh checkout builds without a
//! manual unzip step.
//!
//! The extractor is deliberately dependency-light: a minimal ZIP reader over
//! `std` plus `miniz_oxide` (already in the dependency tree through oxc) for
//! the deflate streams. Supported: METHOD 0 (stored) / 8 (deflate), classic
//! ZIP layout (no ZIP64 — rejected with a clear message), UTF-8 entry names
//! (Python's zipfile writes the flag), CRC-32 verification of every entry,
//! and path-traversal rejection. Extraction only happens when the corpus has
//! no `.js` file — an existing corpus is never touched.

use std::path::{Path, PathBuf};

/// What one restore did — printed by the call sites.
#[derive(Debug)]
pub struct CorpusRestore {
    /// the archive that was extracted
    pub zip: PathBuf,
    /// files written (directory entries excluded)
    pub files: usize,
    /// total UNCOMPRESSED bytes written
    pub bytes: u64,
}

/// Fail-closed corpus presence check for the direct-corpus layout.
///
/// The vendored corpus builds point `[corpus] root` straight at the live
/// business JS tree (`graph/{js,routes,func}` in the host repo) — no
/// `data.zip`, no restore. In that layout `ensure_corpus_dir`'s implicit
/// contract is a hazard: a missing/emptied corpus dir silently passes (the
/// pipeline fails downstream with a vaguer error), and a stray unrelated
/// `<root>.zip` next to the config would be treated as the corpus and
/// extracted. This check closes both: the corpus must exist and hold at
/// least one `.js` file, anything else is an `Err` naming the configured
/// root.
///
/// Selection lives at the call sites via `[corpus] restore_archive`
/// (default `false`): false → this check, true → the legacy `ensure_corpus_dir`.
pub fn corpus_present_check(corpus_root: &Path, configured_root: &str) -> Result<(), String> {
    if corpus_has_js(corpus_root) {
        return Ok(());
    }
    if !corpus_root.is_dir() {
        return Err(format!(
            "corpus root `{configured_root}` (resolved: {}) does not exist — \
check the [corpus] root setting in js2rust.toml",
            corpus_root.display()
        ));
    }
    Err(format!(
        "corpus root `{configured_root}` (resolved: {}) holds no .js file — \
an emptied or misconfigured corpus cannot be translated. Check the \
[corpus] root setting, or the corpus directory contents",
        corpus_root.display()
    ))
}

/// Dispatch on `[corpus] restore_archive` for all corpus-reading entry points
/// (pipeline entry, init surface scan, xtranslate infer, xtranslate survey).
///
/// - `false` (default): fail-closed presence check — hard error on a missing
///   or emptied corpus, no zip is ever touched.
/// - `true`: legacy N50 restore from the sibling `<root>.zip`.
pub fn prepare_corpus(
    data_dir: &Path,
    configured_root: &str,
    restore_archive: bool,
) -> Result<Option<CorpusRestore>, String> {
    if restore_archive {
        return ensure_corpus_dir(data_dir);
    }
    corpus_present_check(data_dir, configured_root)?;
    Ok(None)
}

/// Restore `data_dir` from `<dir_name>.zip` when it holds no `.js` file.
///
/// Legacy N50 layout (corpus shipped as `<root>.zip`, directory local-only).
/// Opt-in since the direct-corpus switch: call sites only reach this when
/// `[corpus] restore_archive = true`.
///
/// `Ok(None)` means "nothing to do": either the corpus is already populated,
/// or no sibling archive exists (the pipeline then fails downstream exactly
/// as it did before this helper existed — empty corpora stay empty).
pub fn ensure_corpus_dir(data_dir: &Path) -> Result<Option<CorpusRestore>, String> {
    // N50a (symlinked corpus layout): when any DIRECT child of the corpus
    // root is a symlink/junction to a directory (func/js/routes -> a live
    // external corpus tree), extraction is FORBIDDEN — the archive writes
    // would travel through the links into the EXTERNAL tree and clobber it
    // with this repo's stale snapshot. Fail closed: do nothing and let the
    // pipeline report the (real) corpus problem downstream.
    if let Ok(entries) = std::fs::read_dir(data_dir) {
        for e in entries.flatten() {
            if std::fs::symlink_metadata(e.path())
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false)
            {
                return Ok(None);
            }
        }
    }
    if corpus_has_js(data_dir) {
        return Ok(None);
    }
    let zip_path = data_dir.with_extension("zip");
    if !zip_path.is_file() {
        return Ok(None);
    }
    let zip_bytes =
        std::fs::read(&zip_path).map_err(|e| format!("read {}: {e}", zip_path.display()))?;
    let entries = read_zip_entries(&zip_bytes)
        .map_err(|e| format!("corpus archive {}: {e}", zip_path.display()))?;
    let dir_name = data_dir
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .ok_or_else(|| format!("corpus root {} has no file name", data_dir.display()))?;
    let parent = data_dir
        .parent()
        .ok_or_else(|| format!("corpus root {} has no parent directory", data_dir.display()))?;

    let mut files = 0usize;
    let mut bytes = 0u64;
    for entry in &entries {
        // Two layouts are supported: entries already carrying the `data/`
        // prefix (extract into the corpus root's PARENT — the archive
        // recreates the directory), and bare entries (extract into the
        // corpus root itself).
        let target = if entry.name.starts_with(&format!("{dir_name}/")) {
            parent.join(&entry.name)
        } else {
            data_dir.join(&entry.name)
        };
        validate_target(&entry.name, &target, parent, &dir_name)?;
        if entry.name.ends_with('/') {
            std::fs::create_dir_all(&target)
                .map_err(|e| format!("create {}: {e}", target.display()))?;
            continue;
        }
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        std::fs::write(&target, &entry.data)
            .map_err(|e| format!("write {}: {e}", target.display()))?;
        files += 1;
        bytes += entry.data.len() as u64;
    }
    Ok(Some(CorpusRestore {
        zip: zip_path,
        files,
        bytes,
    }))
}

/// The corpus counts as present when it holds at least one `.js` file.
/// `follow_links` is REQUIRED for the symlinked-corpus layout (func/js/routes
/// -> external tree): without it the walk yields the link entries but never
/// descends, finds no `.js`, and the restore would then fire — see the
/// symlink guard in [`ensure_corpus_dir`].
fn corpus_has_js(data_dir: &Path) -> bool {
    if !data_dir.is_dir() {
        return false;
    }
    walkdir::WalkDir::new(data_dir)
        .follow_links(true)
        .into_iter()
        .filter_map(Result::ok)
        .any(|e| {
            e.file_type().is_file() && e.path().extension().and_then(|x| x.to_str()) == Some("js")
        })
}

struct ZipEntry {
    /// decoded entry name (UTF-8; trailing `/` marks a directory entry)
    name: String,
    data: Vec<u8>,
}

fn read_zip_entries(zip: &[u8]) -> Result<Vec<ZipEntry>, String> {
    // ---- End Of Central Directory: scan backwards over the possible comment
    let eocd = {
        let min_start = zip.len().saturating_sub(22 + 65_536);
        let mut found = None;
        let mut i = zip.len().checked_sub(22).ok_or("archive too short")?;
        loop {
            if zip[i..].starts_with(&[0x50, 0x4b, 0x05, 0x06]) {
                found = Some(i);
                break;
            }
            if i == min_start {
                break;
            }
            i -= 1;
        }
        found.ok_or("no End Of Central Directory record — not a zip archive")?
    };
    let rd16 = |off: usize| -> usize { u16::from_le_bytes([zip[off], zip[off + 1]]) as usize };
    let rd32 = |off: usize| -> usize {
        u32::from_le_bytes([zip[off], zip[off + 1], zip[off + 2], zip[off + 3]]) as usize
    };
    let cd_entries = rd16(eocd + 10);
    let cd_offset = rd32(eocd + 16);

    let mut out = Vec::with_capacity(cd_entries);
    let mut p = cd_offset;
    for _ in 0..cd_entries {
        if !zip[p..].starts_with(&[0x50, 0x4b, 0x01, 0x02]) {
            return Err(format!("bad central-directory entry at offset {p}"));
        }
        let flags = rd16(p + 8);
        let method = rd16(p + 10);
        let crc = rd32(p + 16) as u32;
        let csize = rd32(p + 20);
        let usize_ = rd32(p + 24);
        let name_len = rd16(p + 28);
        let extra_len = rd16(p + 30);
        let comment_len = rd16(p + 32);
        let lho = rd32(p + 42);
        if csize == 0xFFFF_FFFF || usize_ == 0xFFFF_FFFF || lho == 0xFFFF_FFFF {
            return Err(
                "zip64 archives are not supported (archive too large / too many entries)"
                    .to_string(),
            );
        }
        let name = String::from_utf8_lossy(&zip[p + 46..p + 46 + name_len]).into_owned();
        p += 46 + name_len + extra_len + comment_len;

        // ---- local header: the data offset depends on the LOCAL name/extra
        if !zip[lho..].starts_with(&[0x50, 0x4b, 0x03, 0x04]) {
            return Err(format!("bad local header for `{name}`"));
        }
        let l_name_len = rd16(lho + 26);
        let l_extra_len = rd16(lho + 28);
        let data_start = lho + 30 + l_name_len + l_extra_len;
        let raw = zip
            .get(data_start..data_start + csize)
            .ok_or_else(|| format!("truncated data for `{name}`"))?;
        let data = match method {
            0 => raw.to_vec(),
            8 => miniz_oxide::inflate::decompress_to_vec(raw)
                .map_err(|e| format!("deflate `{name}`: {e}"))?,
            m => {
                return Err(format!(
                    "`{name}`: compression method {m} not supported (need 0/stored or 8/deflate)"
                ));
            }
        };
        if data.len() != usize_ {
            return Err(format!(
                "`{name}`: decompressed size {} != header {}",
                data.len(),
                usize_
            ));
        }
        let actual_crc = crc32(&data);
        if actual_crc != crc {
            return Err(format!(
                "`{name}`: CRC-32 mismatch (header {crc:08x}, actual {actual_crc:08x})"
            ));
        }
        let _ = flags;
        out.push(ZipEntry { name, data });
    }
    Ok(out)
}

fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, slot) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *slot = c;
    }
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc = table[((crc ^ u32::from(b)) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}

/// Reject absolute paths, drive letters and `..` components (zip-slip), and
/// refuse to replace the corpus root itself or anything OUTSIDE it.
fn validate_target(name: &str, target: &Path, parent: &Path, dir_name: &str) -> Result<(), String> {
    if name.starts_with('/') || name.starts_with('\\') {
        return Err(format!("`{name}`: absolute archive path rejected"));
    }
    if name.contains(':') {
        return Err(format!("`{name}`: drive-letter path rejected"));
    }
    if name.split(['/', '\\']).any(|c| c == "..") {
        return Err(format!("`{name}`: `..` traversal rejected"));
    }
    // Containment is guaranteed by construction: the name is relative and
    // traversal-free, so parent.join(name) cannot leave `parent` — the
    // logical component check below only catches layout mistakes (a prefix
    // entry that drifts off the corpus dir). No canonicalize here: on Windows
    // it yields a `\\?\` verbatim prefix that breaks `starts_with` against
    // plain paths.
    if name.starts_with(&format!("{dir_name}/")) && !target.starts_with(parent) {
        return Err(format!(
            "`{name}`: extracts outside the corpus tree (expected under `{dir_name}/`)"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn present_check_accepts_a_live_corpus() {
        let root = temp_root("present_ok");
        std::fs::create_dir_all(root.join("graph/js")).expect("mk");
        std::fs::write(root.join("graph/js/a.js"), b"// live\n").expect("js");
        corpus_present_check(&root.join("graph"), "graph").expect("live corpus passes");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn present_check_rejects_a_missing_root_with_the_configured_name() {
        let root = temp_root("present_missing");
        let err = corpus_present_check(&root.join("nope"), "../../graph")
            .expect_err("missing root must fail");
        assert!(
            err.contains("../../graph") && err.contains("does not exist"),
            "error must name the configured root: {err}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn present_check_rejects_an_emptied_root() {
        let root = temp_root("present_empty");
        std::fs::create_dir_all(root.join("graph/routes")).expect("mk");
        std::fs::write(root.join("graph/notes.txt"), b"not js").expect("txt");
        let err = corpus_present_check(&root.join("graph"), "graph").expect_err("empty must fail");
        assert!(
            err.contains("holds no .js file"),
            "error must state the actual problem: {err}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn prepare_dispatches_on_the_flag() {
        let root = temp_root("prepare");
        // false + live corpus → Ok(None), zip never consulted.
        std::fs::create_dir_all(root.join("data/js")).expect("mk");
        std::fs::write(root.join("data/js/a.js"), b"// live\n").expect("js");
        assert!(
            prepare_corpus(&root.join("data"), "data", false)
                .expect("live passes")
                .is_none()
        );
        // false + missing corpus → the fail-closed error even though a zip
        // exists next to it (presence check must win, no extraction).
        let zip = build_zip(&[(
            "data/js/a.js",
            0,
            b"let a = 1;\n".to_vec(),
            11,
            crc32(b"let a = 1;\n"),
        )]);
        std::fs::write(root.join("elsewhere.zip"), &zip).expect("stray zip");
        let err = prepare_corpus(&root.join("elsewhere"), "elsewhere", false)
            .expect_err("must fail closed");
        assert!(err.contains("does not exist"), "{err}");
        // true + empty dir + sibling zip → legacy restore fires.
        std::fs::write(root.join("legacy.zip"), &zip).expect("legacy zip");
        assert!(
            prepare_corpus(&root.join("legacy"), "legacy", true)
                .expect("restore")
                .is_some()
        );
        assert!(root.join("legacy/data/js/a.js").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Build a classic-layout zip from raw parts (stored entries only; the
    /// deflate fixture below reuses this builder with pre-compressed data).
    fn build_zip(entries: &[(&str, u16, Vec<u8>, usize, u32)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, method, data, usize_len, crc) in entries {
            let lho = out.len();
            out.extend_from_slice(&[0x50, 0x4b, 0x03, 0x04]);
            out.extend_from_slice(&20u16.to_le_bytes()); // version needed
            out.extend_from_slice(&0u16.to_le_bytes()); // flags
            out.extend_from_slice(&method.to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // mtime
            out.extend_from_slice(&0u16.to_le_bytes()); // mdate
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes()); // csize
            out.extend_from_slice(&(*usize_len as u32).to_le_bytes()); // usize
            out.extend_from_slice(&(name.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // extra len
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(data);

            central.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
            central.extend_from_slice(&20u16.to_le_bytes()); // version made by
            central.extend_from_slice(&20u16.to_le_bytes()); // version needed
            central.extend_from_slice(&0u16.to_le_bytes()); // flags
            central.extend_from_slice(&method.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes()); // mtime
            central.extend_from_slice(&0u16.to_le_bytes()); // mdate
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(*usize_len as u32).to_le_bytes());
            central.extend_from_slice(&(name.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes()); // extra len
            central.extend_from_slice(&0u16.to_le_bytes()); // comment len
            central.extend_from_slice(&0u16.to_le_bytes()); // disk
            central.extend_from_slice(&0u16.to_le_bytes()); // int attrs
            central.extend_from_slice(&0u32.to_le_bytes()); // ext attrs
            central.extend_from_slice(&(lho as u32).to_le_bytes());
            central.extend_from_slice(name.as_bytes());
        }
        let cd_offset = out.len();
        out.extend_from_slice(&central);
        let cd_size = out.len() - cd_offset;
        out.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06]);
        out.extend_from_slice(&0u16.to_le_bytes()); // disk
        out.extend_from_slice(&0u16.to_le_bytes()); // cd disk
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(cd_size as u32).to_le_bytes());
        out.extend_from_slice(&(cd_offset as u32).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // comment len
        out
    }

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "js2rust_corpus_archive_{}_{}_{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("create temp root");
        dir
    }

    #[test]
    fn restores_missing_corpus_with_data_prefix() {
        let root = temp_root("prefix");
        let zip = build_zip(&[
            (
                "data/js/a.js",
                0,
                b"let a = 1;\n".to_vec(),
                11,
                crc32(b"let a = 1;\n"),
            ),
            (
                "data/func/b.js",
                0,
                b"export function main(){}".to_vec(),
                24,
                crc32(b"export function main(){}"),
            ),
        ]);
        let zip_path = root.join("data.zip");
        std::fs::write(&zip_path, &zip).expect("write zip");

        let restored = ensure_corpus_dir(&root.join("data"))
            .expect("restore")
            .expect("expected a restore");
        assert_eq!(restored.files, 2);
        assert_eq!(restored.bytes, 11 + 24);
        assert_eq!(
            std::fs::read_to_string(root.join("data/js/a.js")).expect("a.js"),
            "let a = 1;\n"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("data/func/b.js")).expect("b.js"),
            "export function main(){}"
        );
        // second call is a no-op: the corpus now holds .js files
        assert!(
            ensure_corpus_dir(&root.join("data"))
                .expect("second")
                .is_none()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn restores_bare_layout_into_corpus_root() {
        let root = temp_root("bare");
        let zip = build_zip(&[("js/a.js", 0, b"// bare\n".to_vec(), 8, crc32(b"// bare\n"))]);
        let zip_path = root.join("data.zip");
        std::fs::write(&zip_path, &zip).expect("write zip");
        let restored = ensure_corpus_dir(&root.join("data"))
            .expect("restore")
            .expect("expected a restore");
        assert_eq!(restored.files, 1);
        assert!(root.join("data/js/a.js").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn deflate_entry_roundtrips() {
        let root = temp_root("deflate");
        let src = b"const x = 42;\n".repeat(64);
        let compressed = miniz_oxide::deflate::compress_to_vec(&src, 6);
        let zip = build_zip(&[("data/js/big.js", 8, compressed, src.len(), crc32(&src))]);
        let zip_path = root.join("data.zip");
        std::fs::write(&zip_path, &zip).expect("write zip");
        ensure_corpus_dir(&root.join("data")).expect("restore");
        assert_eq!(
            std::fs::read(root.join("data/js/big.js")).expect("big.js"),
            src
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn populated_corpus_is_never_touched() {
        let root = temp_root("populated");
        std::fs::create_dir_all(root.join("data/js")).expect("mk");
        std::fs::write(root.join("data/js/keep.js"), b"// keep\n").expect("js");
        std::fs::write(root.join("data.zip"), b"not a zip").expect("zip");
        // the .js file short-circuits: the bogus archive is never parsed
        assert!(
            ensure_corpus_dir(&root.join("data"))
                .expect("no-op")
                .is_none()
        );
        assert_eq!(
            std::fs::read_to_string(root.join("data/js/keep.js")).expect("kept"),
            "// keep\n"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_zip_is_a_silent_noop() {
        let root = temp_root("nozip");
        std::fs::create_dir_all(root.join("data")).expect("mk");
        assert!(
            ensure_corpus_dir(&root.join("data"))
                .expect("no-op")
                .is_none()
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn zip_slip_is_rejected() {
        let root = temp_root("zipslip");
        let zip = build_zip(&[("data/../evil.js", 0, b"x".to_vec(), 1, crc32(b"x"))]);
        let zip_path = root.join("data.zip");
        std::fs::write(&zip_path, &zip).expect("write zip");
        let err = ensure_corpus_dir(&root.join("data")).expect_err("must reject");
        assert!(err.contains("rejected"), "{err}");
        assert!(!root.join("evil.js").exists());
        assert!(!root.join("data/evil.js").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn crc_mismatch_is_reported() {
        let root = temp_root("crc");
        let zip = build_zip(&[("data/js/a.js", 0, b"abc".to_vec(), 3, 0xDEAD_BEEF)]);
        let zip_path = root.join("data.zip");
        std::fs::write(&zip_path, &zip).expect("write zip");
        let err = ensure_corpus_dir(&root.join("data")).expect_err("must fail");
        assert!(err.contains("CRC-32 mismatch"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
