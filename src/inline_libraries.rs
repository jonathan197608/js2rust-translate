//! inline_libraries.rs — project tables for JS library functions the
//! translator *inlines* instead of lowering to a Host call.
//!
//! Some shared-library helpers cannot cross the Host boundary: their logic
//! inspects the caller's local JSON (`extra.get(...)`, `order[phoneType]`) or
//! forwards a callback body that must be translated in place. Those are
//! declared here and emitted by dedicated emitters in
//! [`crate::rust_translator::stmt`] (Rust tier) and
//! (The script tier this once fed is retired.)
//!
//! `js2rust.toml` `[inline_libraries]` is the only source of entries; the
//! built-in default is empty (only project-agnostic mechanism lives in the
//! crates). The pipeline installs the table once per process — the same
//! pattern as [`crate::host_table`] and [`crate::runtime_globals`] — and a
//! process without an installation answers every query with "unknown".

use std::sync::OnceLock;

use crate::config::{
    FieldExtractConfig, InlineLibrariesConfig, IterCallbackConfig, TranslateConfig,
};

/// A `field_extract` entry: bind N locals from the fields of one JSON argument.
#[derive(Debug, Clone)]
pub struct FieldExtract {
    /// JS function name at the call site.
    pub js_name: String,
    /// Declared name of the JSON parameter (the first argument must be a bare
    /// identifier with this name).
    pub param_name: String,
    /// One binding per emitted local.
    pub bindings: Vec<FieldBinding>,
}

/// One emitted local: `<call_var>_<local_suffix>`.
#[derive(Debug, Clone)]
pub struct FieldBinding {
    pub local_suffix: String,
    pub json_fields: Vec<String>,
    pub default: String,
    pub conditional_fields: Vec<ConditionalField>,
}

/// Presence of `field` selects `value` (used instead of the plain default).
#[derive(Debug, Clone)]
pub struct ConditionalField {
    pub field: String,
    pub value: String,
}

/// An `iter_callback` entry: iterate named card fields of a raw order JSON and
/// translate the callback body in place.
#[derive(Debug, Clone)]
pub struct IterCallback {
    /// JS function name at the call site.
    pub js_name: String,
    /// Raw JSON local the cards are read from.
    pub json_param: String,
    /// Card field names, in iteration order.
    pub phone_types: Vec<String>,
    /// Order-type values accepted by the filter (empty = accept all).
    pub order_types: Vec<String>,
    /// Identifier whose spread expands to `phone_types` at the call site.
    pub phone_type_var: String,
    /// Canonical callback parameter name in the source library (informational).
    pub callback_param: String,
}

/// The installed tables.
pub struct InlineLibraries {
    field_extracts: Vec<FieldExtract>,
    iter_callbacks: Vec<IterCallback>,
    warnings: Vec<String>,
}

impl InlineLibraries {
    /// Read `[inline_libraries]` out of a loaded config. Entries with an
    /// unknown `inline_kind` or a payload that does not match its schema are
    /// skipped and recorded in [`Self::warnings`].
    pub fn from_config(cfg: &TranslateConfig) -> Self {
        Self::from_section(&cfg.inline_libraries)
    }

    /// Same as [`Self::from_config`], for a bare section (tests).
    pub fn from_section(section: &InlineLibrariesConfig) -> Self {
        let mut field_extracts = Vec::new();
        let mut iter_callbacks = Vec::new();
        let mut warnings = Vec::new();
        for entry in &section.functions {
            let payload = match entry.config.clone() {
                Some(v) => v,
                None => {
                    warnings.push(format!(
                        "`{}` ({}): missing `config` payload",
                        entry.js_name, entry.inline_kind
                    ));
                    continue;
                }
            };
            match entry.inline_kind.as_str() {
                "field_extract" => match payload.try_into::<FieldExtractConfig>() {
                    Ok(c) => field_extracts.push(FieldExtract {
                        js_name: entry.js_name.clone(),
                        param_name: c.param_name,
                        bindings: c
                            .bindings
                            .into_iter()
                            .map(|b| FieldBinding {
                                local_suffix: b.local_suffix,
                                json_fields: b.json_fields,
                                default: b.default,
                                conditional_fields: b
                                    .conditional_fields
                                    .into_iter()
                                    .map(|c| ConditionalField {
                                        field: c.field,
                                        value: c.value,
                                    })
                                    .collect(),
                            })
                            .collect(),
                    }),
                    Err(e) => warnings.push(format!(
                        "`{}` (field_extract): bad payload: {}",
                        entry.js_name, e
                    )),
                },
                "iter_callback" => match payload.try_into::<IterCallbackConfig>() {
                    Ok(c) => iter_callbacks.push(IterCallback {
                        js_name: entry.js_name.clone(),
                        json_param: c.json_param,
                        phone_types: c.phone_types,
                        order_types: c.order_types,
                        phone_type_var: c.phone_type_var,
                        callback_param: c.callback_param,
                    }),
                    Err(e) => warnings.push(format!(
                        "`{}` (iter_callback): bad payload: {}",
                        entry.js_name, e
                    )),
                },
                other => warnings.push(format!(
                    "`{}`: unknown inline_kind `{}`",
                    entry.js_name, other
                )),
            }
        }
        InlineLibraries {
            field_extracts,
            iter_callbacks,
            warnings,
        }
    }

    /// Payload problems found while parsing the section (empty when clean).
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// The `field_extract` entry named `js_name`, if any.
    pub fn field_extract(&self, js_name: &str) -> Option<&FieldExtract> {
        self.field_extracts.iter().find(|f| f.js_name == js_name)
    }

    /// The `iter_callback` entry named `js_name`, if any.
    pub fn iter_callback(&self, js_name: &str) -> Option<&IterCallback> {
        self.iter_callbacks.iter().find(|c| c.js_name == js_name)
    }

    /// Whether any `iter_callback` entry is *mentioned* in `source`. The
    /// `load()` translation must keep the raw JSON alive when a later
    /// `iter_callback` call reads it back; the mention check is textual
    /// because the decision is made before the call site is translated.
    pub fn source_mentions_iter_callback(&self, source: &str) -> bool {
        self.iter_callbacks
            .iter()
            .any(|c| source.contains(&format!("{}(", c.js_name)))
    }
}

// --- process-wide installation ----------------------------------------------

static ACTIVE: OnceLock<&'static InlineLibraries> = OnceLock::new();

/// Install the project tables. Codegen expands exactly one per process; the
/// first install wins and later ones are ignored.
pub fn install(tables: InlineLibraries) -> &'static InlineLibraries {
    let leaked: &'static InlineLibraries = Box::leak(Box::new(tables));
    match ACTIVE.set(leaked) {
        Ok(()) => leaked,
        Err(_) => ACTIVE.get().expect("set immediately above"),
    }
}

/// Install the tables described by a loaded config, reporting payload problems.
pub fn install_from_config(cfg: &TranslateConfig) -> &'static InlineLibraries {
    let tables = install(InlineLibraries::from_config(cfg));
    for w in tables.warnings() {
        println!("inline_libraries: {w}");
    }
    tables
}

/// The installed tables, if any were installed.
pub fn active() -> Option<&'static InlineLibraries> {
    ACTIVE.get().copied()
}

/// Look up a `field_extract` entry — see [`InlineLibraries::field_extract`].
pub fn field_extract(js_name: &str) -> Option<&'static FieldExtract> {
    active().and_then(|t| t.field_extract(js_name))
}

/// Look up an `iter_callback` entry — see [`InlineLibraries::iter_callback`].
pub fn iter_callback(js_name: &str) -> Option<&'static IterCallback> {
    active().and_then(|t| t.iter_callback(js_name))
}

/// Whether `source` mentions an installed `iter_callback` function — see
/// [`InlineLibraries::source_mentions_iter_callback`].
pub fn source_mentions_iter_callback(source: &str) -> bool {
    active().is_some_and(|t| t.source_mentions_iter_callback(source))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::InlineFunctionEntry;

    fn tables() -> InlineLibraries {
        let section = InlineLibrariesConfig {
            functions: vec![
                InlineFunctionEntry {
                    js_name: "extractOp".into(),
                    inline_kind: "field_extract".into(),
                    config: Some(
                        toml::from_str(
                            r#"
param_name = "extra"
[[bindings]]
local_suffix = "account"
json_fields = ["pk", "agent_pk"]
default = "nobody"
[[bindings]]
local_suffix = "from"
json_fields = ["source"]
default = "unknown"
[[bindings.conditional_fields]]
field = "pk"
value = "center"
"#,
                        )
                        .unwrap(),
                    ),
                },
                InlineFunctionEntry {
                    js_name: "walk".into(),
                    inline_kind: "iter_callback".into(),
                    config: Some(
                        toml::from_str(
                            r#"
json_param = "raw_json"
phone_types = ["a", "b"]
order_types = ["new"]
phone_type_var = "allTypes"
callback_param = "card"
"#,
                        )
                        .unwrap(),
                    ),
                },
            ],
        };
        InlineLibraries::from_section(&section)
    }

    #[test]
    fn defaults_are_empty() {
        let t = InlineLibraries::from_config(&TranslateConfig::defaults());
        assert!(t.field_extract("extractOp").is_none());
        assert!(t.iter_callback("walk").is_none());
        assert!(t.warnings().is_empty());
        assert!(!t.source_mentions_iter_callback("walk(x, y)"));
    }

    #[test]
    fn entries_answer_by_name() {
        let t = tables();
        assert!(t.warnings().is_empty(), "{:?}", t.warnings());

        let f = t.field_extract("extractOp").unwrap();
        assert_eq!(f.param_name, "extra");
        assert_eq!(f.bindings.len(), 2);
        assert_eq!(f.bindings[0].local_suffix, "account");
        assert_eq!(f.bindings[0].json_fields, ["pk", "agent_pk"]);
        assert_eq!(f.bindings[0].default, "nobody");
        assert_eq!(f.bindings[1].conditional_fields[0].value, "center");

        let c = t.iter_callback("walk").unwrap();
        assert_eq!(c.json_param, "raw_json");
        assert_eq!(c.phone_types, ["a", "b"]);
        assert_eq!(c.order_types, ["new"]);
        assert_eq!(c.phone_type_var, "allTypes");
        assert_eq!(c.callback_param, "card");

        assert!(t.source_mentions_iter_callback("const x = walk(o, c);"));
        assert!(!t.source_mentions_iter_callback("const y = walker(o, c);"));
    }

    #[test]
    fn bad_entries_are_reported_not_fatal() {
        let section = InlineLibrariesConfig {
            functions: vec![
                InlineFunctionEntry {
                    js_name: "broken".into(),
                    inline_kind: "field_extract".into(),
                    config: Some(toml::from_str("bindings = []").unwrap()),
                },
                InlineFunctionEntry {
                    js_name: "mystery".into(),
                    inline_kind: "no_such_kind".into(),
                    config: Some(toml::Value::Boolean(true)),
                },
                InlineFunctionEntry {
                    js_name: "empty".into(),
                    inline_kind: "iter_callback".into(),
                    config: None,
                },
            ],
        };
        let t = InlineLibraries::from_section(&section);
        assert_eq!(t.warnings().len(), 3, "{:?}", t.warnings());
        assert!(t.field_extract("broken").is_none());
        assert!(t.iter_callback("mystery").is_none());
        assert!(t.iter_callback("empty").is_none());
    }
}
