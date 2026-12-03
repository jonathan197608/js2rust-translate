//! runtime_globals.rs — project tables for identifiers the JS runtime injects.
//!
//! Two `js2rust.toml` sections carry *project* data here:
//!
//! * `[runtime_globals]` — identifiers that are neither standard JS syntax nor
//!   declared in the source (a request-code parameter, a preview flag, ...),
//!   each lowered to a fixed Rust expression.
//! * `[constants]` `time` — uppercase name → millisecond value, inlined as the
//!   numeric literal wherever the name appears.
//!
//! The built-in default is empty: only project-agnostic mechanism lives in the
//! crates. The pipeline installs the configured tables once per process (the
//! same pattern as [`crate::host_table`]); a process without an installation
//! answers every query with "unknown".

use std::sync::OnceLock;

use crate::config::{RuntimeGlobalEntry, TimeConstant, TranslateConfig};

/// The installed tables.
pub struct RuntimeGlobals {
    globals: Vec<RuntimeGlobalEntry>,
    time: Vec<TimeConstant>,
}

impl RuntimeGlobals {
    /// Read both sections out of a loaded config.
    pub fn from_config(cfg: &TranslateConfig) -> Self {
        RuntimeGlobals {
            globals: cfg.runtime_globals.globals.clone(),
            time: cfg.constants.time.clone(),
        }
    }

    /// The `[runtime_globals]` entry named `name`, if any.
    pub fn global(&self, name: &str) -> Option<&RuntimeGlobalEntry> {
        self.globals.iter().find(|g| g.js_name == name)
    }

    /// The value of a `[[constants.time]]` entry.
    pub fn time_ms(&self, name: &str) -> Option<i64> {
        self.time.iter().find(|c| c.name == name).map(|c| c.ms)
    }

    /// Whether `name` is an entry-signature parameter name (`kind = "param"`) —
    /// the names the entry gates accept for the first argument.
    pub fn is_param(&self, name: &str) -> bool {
        self.globals
            .iter()
            .any(|g| g.js_name == name && g.kind.eq_ignore_ascii_case("param"))
    }

    /// Whether `name` is an injected runtime global (`kind = "global"`). These
    /// lower to a fixed Rust expression (usually a `host.*()` call), so they
    /// are NOT locals: a helper that mentions one must not capture it.
    pub fn is_global(&self, name: &str) -> bool {
        self.globals
            .iter()
            .any(|g| g.js_name == name && g.kind.eq_ignore_ascii_case("global"))
    }
}

// --- process-wide installation ----------------------------------------------

static ACTIVE: OnceLock<&'static RuntimeGlobals> = OnceLock::new();

/// Install the project tables. Codegen and macro expansion install exactly one
/// per process; the first install wins and later ones are ignored.
pub fn install(tables: RuntimeGlobals) -> &'static RuntimeGlobals {
    let leaked: &'static RuntimeGlobals = Box::leak(Box::new(tables));
    match ACTIVE.set(leaked) {
        Ok(()) => leaked,
        Err(_) => ACTIVE.get().expect("set immediately above"),
    }
}

/// Install the tables described by a loaded config.
pub fn install_from_config(cfg: &TranslateConfig) -> &'static RuntimeGlobals {
    install(RuntimeGlobals::from_config(cfg))
}

/// The installed tables, if any were installed.
pub fn active() -> Option<&'static RuntimeGlobals> {
    ACTIVE.get().copied()
}

/// Look up a runtime global — see [`RuntimeGlobals::global`].
pub fn global(name: &str) -> Option<&'static RuntimeGlobalEntry> {
    active().and_then(|t| t.global(name))
}

/// Look up a time constant — see [`RuntimeGlobals::time_ms`].
pub fn time_ms(name: &str) -> Option<i64> {
    active().and_then(|t| t.time_ms(name))
}

/// Whether `name` is an entry-signature parameter — see
/// [`RuntimeGlobals::is_param`].
pub fn is_param(name: &str) -> bool {
    active().is_some_and(|t| t.is_param(name))
}

/// Whether `name` is an injected runtime global — see
/// [`RuntimeGlobals::is_global`].
pub fn is_global(name: &str) -> bool {
    active().is_some_and(|t| t.is_global(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ConstantsConfig, RuntimeGlobalsConfig};

    fn tables() -> RuntimeGlobals {
        let mut cfg = TranslateConfig::defaults();
        cfg.runtime_globals = RuntimeGlobalsConfig {
            globals: vec![
                RuntimeGlobalEntry {
                    js_name: "code".into(),
                    rust_expr: "code".into(),
                    js_type: "Str".into(),
                    kind: "param".into(),
                },
                RuntimeGlobalEntry {
                    js_name: "isPreview".into(),
                    rust_expr: "host.is_preview()".into(),
                    js_type: "Bool".into(),
                    kind: "global".into(),
                },
            ],
        };
        cfg.constants = ConstantsConfig {
            time: vec![TimeConstant {
                name: "DAY_MS".into(),
                ms: 86_400_000,
            }],
        };
        RuntimeGlobals::from_config(&cfg)
    }

    #[test]
    fn defaults_are_empty() {
        let t = RuntimeGlobals::from_config(&TranslateConfig::defaults());
        assert!(t.global("code").is_none());
        assert!(t.time_ms("DAY_MS").is_none());
        assert!(!t.is_param("code"));
    }

    #[test]
    fn tables_answer_by_name() {
        let t = tables();
        assert_eq!(t.global("code").unwrap().rust_expr, "code");
        assert_eq!(t.global("isPreview").unwrap().js_type, "Bool");
        assert!(t.is_param("code"), "kind = param");
        assert!(!t.is_param("isPreview"), "kind = global");
        assert!(
            t.is_global("isPreview"),
            "kind = global lowers to host.is_preview()"
        );
        assert!(!t.is_global("code"), "kind = param is a captured local");
        assert_eq!(t.time_ms("DAY_MS"), Some(86_400_000));
        assert!(t.time_ms("HOUR_MS").is_none());
    }
}
