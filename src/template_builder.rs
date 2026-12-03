//! template_builder.rs — the project's stateless JS "template builder" class.
//!
//! `[template_builder]` in `js2rust.toml` names one library class whose
//! instances are pure string-fragment builders (sync.js `TemplateFunc`):
//!
//! ```js
//! const template = new TemplateFunc();
//! template.list(arr, (item, i) => `...`)   // concat of cb(item, i) over arr
//! template.if(cond, () => `...`)           // cb() when cond, else ""
//! template.stringify(obj)                  // recursively escaped copy
//! template.clearIf(cb)                     // cb(<counting receiver>), dropped
//!                                          // when nothing was kept
//! ```
//!
//! The crates keep only the *shapes* — how many arguments each method takes
//! and how the callback is wired. Which class, which method names and which
//! corpus fn backs `stringify` is project data. The table is disabled unless
//! `ctor` is set, so an unconfigured process translates no builder call and
//! every such file keeps failing its Rust attempt exactly as before.
//!
//! Installed once per process exactly like [`crate::host_table`],
//! [`crate::route_ctors`] and friends.

use std::sync::OnceLock;

use crate::config::TranslateConfig;

/// The installed template-builder table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateBuilder {
    /// Constructor name as written in the corpus (`new <ctor>()`).
    pub ctor: String,
    /// Method concatenating a callback's result over an array argument.
    pub list_method: String,
    /// Method yielding a callback's result only when a condition is truthy.
    pub cond_method: String,
    /// Method recursively escaping every string of an object argument.
    pub stringify_method: String,
    /// `src/corpus_lib.rs` fn behind `stringify_method`.
    pub stringify_fn: String,
    /// Method handing its callback a *counting* receiver: the callback builds
    /// a fragment, the receiver's `if` method keeps a sub-fragment and bumps
    /// the count, and the whole thing renders only when the count is > 0.
    /// Empty when the project has no such method.
    pub clear_method: String,
    /// The counting receiver's conditional method (see `clear_method`).
    pub clear_if_method: String,
}

impl TemplateBuilder {
    /// Read the table from `[template_builder]`. `None` when the section is
    /// absent or incomplete — that is not an error, it just means the corpus
    /// has no such class and the calls keep failing closed.
    pub fn from_config(cfg: &TranslateConfig) -> Option<Self> {
        let c = &cfg.template_builder;
        if c.ctor.is_empty()
            || c.list_method.is_empty()
            || c.cond_method.is_empty()
            || c.stringify_method.is_empty()
            || c.stringify_fn.is_empty()
        {
            return None;
        }
        Some(TemplateBuilder {
            ctor: c.ctor.clone(),
            list_method: c.list_method.clone(),
            cond_method: c.cond_method.clone(),
            stringify_method: c.stringify_method.clone(),
            stringify_fn: c.stringify_fn.clone(),
            // The counting shape is optional: it is enabled only when BOTH
            // names are configured, so a project without it keeps translating
            // exactly as before.
            clear_method: if c.clear_if_method.is_empty() {
                String::new()
            } else {
                c.clear_method.clone()
            },
            clear_if_method: if c.clear_method.is_empty() {
                String::new()
            } else {
                c.clear_if_method.clone()
            },
        })
    }

    /// Is this the instance's constructor? (`new TemplateFunc()`)
    pub fn is_ctor(&self, name: &str) -> bool {
        name == self.ctor
    }

    /// Is `method` the concat-over-array builder?
    pub fn is_list(&self, method: &str) -> bool {
        method == self.list_method
    }

    /// Is `method` the conditional-fragment builder?
    pub fn is_cond(&self, method: &str) -> bool {
        method == self.cond_method
    }

    /// Is `method` the recursive-escape builder?
    pub fn is_stringify(&self, method: &str) -> bool {
        method == self.stringify_method
    }

    /// Is `method` the counting-fragment builder (`clearIf`)?
    pub fn is_clear(&self, method: &str) -> bool {
        !self.clear_method.is_empty() && method == self.clear_method
    }

    /// Is `method` the counting receiver's own conditional (`clearFunc.if`)?
    pub fn is_clear_if(&self, method: &str) -> bool {
        !self.clear_if_method.is_empty() && method == self.clear_if_method
    }
}

// --- process-wide installation ----------------------------------------------

static ACTIVE: OnceLock<&'static Option<TemplateBuilder>> = OnceLock::new();

/// Install the table. First install wins; later ones are ignored.
pub fn install(table: Option<TemplateBuilder>) -> &'static Option<TemplateBuilder> {
    let leaked: &'static Option<TemplateBuilder> = Box::leak(Box::new(table));
    match ACTIVE.set(leaked) {
        Ok(()) => leaked,
        Err(_) => ACTIVE.get().expect("set immediately above"),
    }
}

/// Install the table described by a loaded config.
pub fn install_from_config(cfg: &TranslateConfig) -> &'static Option<TemplateBuilder> {
    install(TemplateBuilder::from_config(cfg))
}

/// The installed table, if the project configured one.
pub fn active() -> Option<&'static TemplateBuilder> {
    ACTIVE.get().and_then(|t| t.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TemplateBuilderConfig;

    fn cfg_with(c: TemplateBuilderConfig) -> TranslateConfig {
        let mut cfg = TranslateConfig::defaults();
        cfg.template_builder = c;
        cfg
    }

    fn full() -> TemplateBuilderConfig {
        TemplateBuilderConfig {
            ctor: "TemplateFunc".into(),
            list_method: "list".into(),
            cond_method: "if".into(),
            stringify_method: "stringify".into(),
            stringify_fn: "js_template_stringify".into(),
            clear_method: "clearIf".into(),
            clear_if_method: "if".into(),
        }
    }

    #[test]
    fn defaults_have_no_table() {
        assert!(TemplateBuilder::from_config(&TranslateConfig::defaults()).is_none());
    }

    #[test]
    fn a_partial_section_is_dropped_whole() {
        let mut c = full();
        c.stringify_fn = String::new();
        assert!(TemplateBuilder::from_config(&cfg_with(c)).is_none());
    }

    #[test]
    fn a_complete_section_enables_the_three_shapes() {
        let t = TemplateBuilder::from_config(&cfg_with(full())).expect("configured");
        assert!(t.is_ctor("TemplateFunc"));
        assert!(!t.is_ctor("ClearFunc"));
        assert!(t.is_list("list"));
        assert!(t.is_cond("if"));
        assert!(t.is_stringify("stringify"));
        // The constructor name is not also a method, and vice versa.
        assert!(!t.is_list("if"));
        assert!(!t.is_stringify("list"));
    }

    #[test]
    fn the_counting_shape_is_optional() {
        // Configured on both sides -> both spellings live.
        let t = TemplateBuilder::from_config(&cfg_with(full())).expect("configured");
        assert!(t.is_clear("clearIf"));
        assert!(t.is_clear_if("if"));

        // Half-configured -> the shape is off, the other three still work.
        let mut c = full();
        c.clear_if_method = String::new();
        let t = TemplateBuilder::from_config(&cfg_with(c.clone())).expect("configured");
        assert!(!t.is_clear("clearIf"));
        assert!(!t.is_clear_if("if"));
        assert!(t.is_list("list"));

        c = full();
        c.clear_method = String::new();
        let t = TemplateBuilder::from_config(&cfg_with(c)).expect("configured");
        assert!(!t.is_clear("clearIf"));
        assert!(!t.is_clear_if("if"));
    }
}
