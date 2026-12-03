//! corpus_kinds.rs — the corpus' file-kind table.
//!
//! `[[corpus.kinds]]` maps a directory onto a kind name. Everything else the
//! pipeline derives from that mapping is *convention*, not corpus data:
//!
//! * the struct-name prefix a generated type gets (`Route104` / `Func104`),
//!   plus the fallback prefix for paths outside every configured kind;
//! * which kind is "func-like" (its entry fn is implicit, e.g. `main(req)`) —
//!   every other kind is route-like;
//! * the kind name reported in `manifest.json`.
//!
//! Installed once per process like the other project tables
//! ([`crate::host_table`], [`crate::runtime_globals`],
//! [`crate::route_ctors`]); without an installation the conventional
//! `routes` / `func` / `Js` naming applies.

use std::sync::OnceLock;

use crate::config::{CorpusConfig, CorpusKind};

/// One configured kind: its directory, kind name and struct-name prefix.
#[derive(Debug, Clone)]
pub struct KindEntry {
    /// Directory relative to the corpus root, e.g. `routes`.
    pub dir: String,
    /// Kind name, e.g. `Route`.
    pub name: String,
    /// Struct-name prefix generated types of this kind receive.
    pub prefix: String,
}

/// The installed kind table.
pub struct CorpusKinds {
    kinds: Vec<KindEntry>,
    /// Kind name meaning "func-like" (implicit entry fn).
    func_kind: String,
    /// Struct-name prefix for paths outside every configured kind.
    other_prefix: String,
}

impl CorpusKinds {
    pub fn from_config(cfg: &CorpusConfig) -> Self {
        CorpusKinds {
            kinds: cfg.kinds.iter().map(kind_entry).collect(),
            func_kind: cfg.func_kind.clone(),
            other_prefix: cfg.other_prefix.clone(),
        }
    }

    /// The kind entry a corpus-relative path belongs to. Accepts both path
    /// separators.
    fn entry_of(&self, rel_path: &str) -> Option<&KindEntry> {
        self.kinds.iter().find(|k| {
            rel_path.starts_with(&format!("{}/", k.dir))
                || rel_path.starts_with(&format!("{}\\", k.dir))
        })
    }

    /// Struct-name prefix for a path.
    pub fn prefix_of(&self, rel_path: &str) -> &str {
        self.entry_of(rel_path)
            .map_or(self.other_prefix.as_str(), |k| k.prefix.as_str())
    }

    /// Kind name for a path (`None` outside every configured kind).
    pub fn name_of(&self, rel_path: &str) -> Option<&str> {
        self.entry_of(rel_path).map(|k| k.name.as_str())
    }

    /// Whether a path belongs to the func-like kind.
    pub fn is_func(&self, rel_path: &str) -> bool {
        self.entry_of(rel_path)
            .is_some_and(|k| k.name.eq_ignore_ascii_case(&self.func_kind))
    }
}

/// Resolve one entry's prefix: explicit `prefix`, else the kind name.
fn kind_entry(k: &CorpusKind) -> KindEntry {
    KindEntry {
        dir: k.dir.clone(),
        name: k.kind.clone(),
        prefix: if k.prefix.is_empty() {
            k.kind.clone()
        } else {
            k.prefix.clone()
        },
    }
}

// --- process-wide installation ----------------------------------------------

static ACTIVE: OnceLock<&'static CorpusKinds> = OnceLock::new();

/// Install the project table. First install wins; later ones are ignored.
pub fn install(tables: CorpusKinds) -> &'static CorpusKinds {
    let leaked: &'static CorpusKinds = Box::leak(Box::new(tables));
    match ACTIVE.set(leaked) {
        Ok(()) => leaked,
        Err(_) => ACTIVE.get().expect("set immediately above"),
    }
}

/// Install the table described by a loaded config.
pub fn install_from_config(cfg: &CorpusConfig) -> &'static CorpusKinds {
    install(CorpusKinds::from_config(cfg))
}

/// The installed table, if any was installed.
pub fn active() -> Option<&'static CorpusKinds> {
    ACTIVE.get().copied()
}

/// Struct-name prefix for a path — the installed table's answer, or the
/// conventional `routes` / `func` / `Js` naming without an installation.
pub fn struct_prefix(rel_path: &str) -> &'static str {
    match active() {
        Some(k) => k.prefix_of(rel_path),
        None => {
            if rel_path.contains("routes") {
                "Route"
            } else if rel_path.contains("func") {
                "Func"
            } else {
                "Js"
            }
        }
    }
}

/// Whether a path is a func-like file — see [`CorpusKinds::is_func`].
pub fn is_func(rel_path: &str) -> bool {
    match active() {
        Some(k) => k.is_func(rel_path),
        None => rel_path.contains("func"),
    }
}

/// The kind name for a path — see [`CorpusKinds::name_of`].
pub fn name_of(rel_path: &str) -> Option<&'static str> {
    active().and_then(|k| k.name_of(rel_path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TranslateConfig;

    fn cfg_with(kinds: Vec<CorpusKind>, func_kind: &str, other_prefix: &str) -> CorpusConfig {
        let mut cfg = TranslateConfig::defaults();
        cfg.corpus.kinds = kinds;
        cfg.corpus.func_kind = func_kind.to_string();
        cfg.corpus.other_prefix = other_prefix.to_string();
        cfg.corpus
    }

    fn kind(dir: &str, name: &str, prefix: &str) -> CorpusKind {
        CorpusKind {
            dir: dir.to_string(),
            kind: name.to_string(),
            prefix: prefix.to_string(),
        }
    }

    #[test]
    fn prefix_defaults_to_the_kind_name() {
        let t = CorpusKinds::from_config(&cfg_with(
            vec![kind("routes", "Route", ""), kind("func", "Func", "")],
            "Func",
            "Js",
        ));
        assert_eq!(t.prefix_of("routes/104.js"), "Route");
        assert_eq!(t.prefix_of("func/x.js"), "Func");
        assert_eq!(t.prefix_of("other/x.js"), "Js");
        // Both separators resolve.
        assert_eq!(t.prefix_of("routes\\104.js"), "Route");
    }

    #[test]
    fn explicit_prefix_wins() {
        let t =
            CorpusKinds::from_config(&cfg_with(vec![kind("routes", "Route", "R")], "Func", "Js"));
        assert_eq!(t.prefix_of("routes/104.js"), "R");
    }

    #[test]
    fn func_kind_name_is_configurable() {
        let t = CorpusKinds::from_config(&cfg_with(
            vec![kind("handlers", "Handler", "")],
            "Handler",
            "Js",
        ));
        assert!(t.is_func("handlers/x.js"));
        assert!(!t.is_func("routes/x.js"));
        assert_eq!(t.name_of("handlers/x.js"), Some("Handler"));
        assert_eq!(t.name_of("routes/x.js"), None);
    }

    #[test]
    fn uninstalled_falls_back_to_the_convention() {
        // No installation in this test process (other tests never call
        // `install`), so the built-in conventions answer.
        assert_eq!(struct_prefix("routes/104.js"), "Route");
        assert_eq!(struct_prefix("func/x.js"), "Func");
        assert_eq!(struct_prefix("js/x.js"), "Js");
        assert!(is_func("func/x.js"));
    }
}
