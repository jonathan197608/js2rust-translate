//! route_ctors.rs — the project's route-builder DSL and its domain constants.
//!
//! Two `js2rust.toml` sections carry *project* data here:
//!
//! * `[route_struct]` — the route struct's Rust type name plus the domain
//!   constants its generated constructors and the translator both need
//!   (the suspend/success route values, the millisecond→stored-unit divisor,
//!   the default and negative-fallback delays, the field types).
//! * `[route_constructors]` — the JS runtime's route-builder functions
//!   (`newRoute`, `newMsg`, …). Not standard JS: each entry maps a JS name
//!   onto a generated constructor call, picked by the entry's *shape*.
//!
//! The crates keep only the shapes — how many arguments a constructor takes
//! and how they marshal. Which JS name uses which shape, and every domain
//! constant, is project data. The built-in tables are empty, so an
//! unconfigured process translates no constructor at all.
//!
//! Installed once per process exactly like [`crate::host_table`] and
//! [`crate::runtime_globals`]; a process without an installation answers
//! "unknown" (and the domain falls back to the documented conventions).

use std::sync::OnceLock;

use crate::config::{RouteField, RouteStructConfig, TranslateConfig};

/// How a route constructor is written in JS and lowered to Rust.
///
/// The shape fixes everything project-agnostic about a constructor: the
/// argument list and the marshalling of each argument. Which JS name and
/// which generated `impl` method use it comes from the config entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CtorShape {
    /// `(route, remark?, keep_flags?)` — a route transition.
    Route,
    /// `(msg)` — a message-only result.
    Msg,
    /// `(msg, delay?)` — a message result; an omitted delay falls back to the
    /// domain's `default_delay_ms`.
    MsgDelayOpt,
    /// `(msg, delay)` — a message result with an explicit delay.
    MsgDelay,
    /// `(delay)` — a delay-only result (the ctor applies the negative
    /// fallback itself).
    Delay,
    /// `(delay)` — a delay-only result emitted as a struct literal instead of
    /// a ctor call (no negative fallback). Fields come from
    /// `[[route_struct.fields]]`; the `delay` field is the argument, every
    /// other field is filled from its `semantics` role or `None`.
    DelayInline,
}

impl CtorShape {
    /// Parse the config's `shape` string.
    pub fn parse(name: &str) -> Option<CtorShape> {
        match name {
            "route" => Some(CtorShape::Route),
            "msg" => Some(CtorShape::Msg),
            "msg_delay_opt" => Some(CtorShape::MsgDelayOpt),
            "msg_delay" => Some(CtorShape::MsgDelay),
            "delay" => Some(CtorShape::Delay),
            "delay_inline" => Some(CtorShape::DelayInline),
            _ => None,
        }
    }
}

/// One configured route constructor.
#[derive(Debug, Clone)]
pub struct RouteCtor {
    /// JS name as written in the corpus.
    pub js_name: String,
    /// Generated `impl` method it lowers to (unused by `DelayInline`).
    pub ctor: String,
    pub shape: CtorShape,
}

/// The route struct's domain constants (`[route_struct]` values the
/// translator and the generated constructors must agree on).
#[derive(Debug, Clone)]
pub struct RouteDomain {
    /// Rust type name of the route struct.
    pub name: String,
    /// Rust type of the `route` field.
    pub route_field_type: String,
    /// Rust type of the `delay` field.
    pub delay_field_type: String,
    /// Millisecond → stored delay unit divisor.
    pub ms_to_unit_divisor: i64,
    /// Delay substituted when a `msg_delay_opt` call omits it.
    pub default_delay_ms: i64,
    /// Delay substituted for a negative argument.
    pub negative_delay_fallback_ms: i64,
    /// Route value meaning "stay".
    pub suspend_route: i64,
    /// Route value meaning "success message".
    pub success_route: i64,
}

impl Default for RouteDomain {
    fn default() -> Self {
        let cfg = RouteStructConfig::default();
        RouteDomain::from_config(&cfg)
    }
}

impl RouteDomain {
    /// Read the domain constants out of `[route_struct]`.
    pub fn from_config(cfg: &RouteStructConfig) -> Self {
        RouteDomain {
            name: cfg.name.clone(),
            route_field_type: cfg.route_field_type.clone(),
            delay_field_type: cfg.delay_field_type.clone(),
            ms_to_unit_divisor: cfg.ms_to_unit_divisor,
            default_delay_ms: cfg.default_delay_ms,
            negative_delay_fallback_ms: cfg.negative_delay_fallback_ms,
            suspend_route: cfg.suspend_route,
            success_route: cfg.success_route,
        }
    }
}

/// The installed route-constructor tables.
pub struct RouteCtors {
    ctors: Vec<RouteCtor>,
    /// `[[route_struct.fields]]` — drives the `DelayInline` literal.
    fields: Vec<RouteField>,
    domain: RouteDomain,
    /// Bad config entries (unknown shape, empty js_name) — surfaced so the
    /// caller can warn; they never abort the run.
    pub warnings: Vec<String>,
}

impl RouteCtors {
    /// Build the tables from a loaded config. Entries with an unknown shape or
    /// an empty `js_name` are dropped into `warnings`.
    pub fn from_config(cfg: &TranslateConfig) -> Self {
        let mut ctors = Vec::new();
        let mut warnings = Vec::new();
        for e in &cfg.route_constructors.constructors {
            if e.js_name.is_empty() {
                warnings.push("route_constructors: entry with empty js_name".to_string());
                continue;
            }
            let Some(shape) = CtorShape::parse(&e.shape) else {
                warnings.push(format!(
                    "route_constructors `{}`: unknown shape `{}` (route | msg | \
                     msg_delay_opt | msg_delay | delay | delay_inline)",
                    e.js_name, e.shape
                ));
                continue;
            };
            if shape != CtorShape::DelayInline && e.ctor.is_empty() {
                warnings.push(format!(
                    "route_constructors `{}`: shape `{}` needs a `ctor`",
                    e.js_name, e.shape
                ));
                continue;
            }
            ctors.push(RouteCtor {
                js_name: e.js_name.clone(),
                ctor: e.ctor.clone(),
                shape,
            });
        }
        RouteCtors {
            ctors,
            fields: cfg.route_struct.fields.clone(),
            domain: RouteDomain::from_config(&cfg.route_struct),
            warnings,
        }
    }

    /// The constructor entry named `js`, if any.
    pub fn ctor(&self, js: &str) -> Option<&RouteCtor> {
        self.ctors.iter().find(|c| c.js_name == js)
    }

    pub fn domain(&self) -> &RouteDomain {
        &self.domain
    }

    pub fn fields(&self) -> &[RouteField] {
        &self.fields
    }
}

// --- process-wide installation ----------------------------------------------

static ACTIVE: OnceLock<&'static RouteCtors> = OnceLock::new();

/// Install the project tables. First install wins; later ones are ignored.
pub fn install(tables: RouteCtors) -> &'static RouteCtors {
    let leaked: &'static RouteCtors = Box::leak(Box::new(tables));
    match ACTIVE.set(leaked) {
        Ok(()) => leaked,
        Err(_) => ACTIVE.get().expect("set immediately above"),
    }
}

/// Install the tables described by a loaded config.
pub fn install_from_config(cfg: &TranslateConfig) -> &'static RouteCtors {
    install(RouteCtors::from_config(cfg))
}

/// The installed tables, if any were installed.
pub fn active() -> Option<&'static RouteCtors> {
    ACTIVE.get().copied()
}

/// Look up a constructor entry — see [`RouteCtors::ctor`].
pub fn ctor(js: &str) -> Option<&'static RouteCtor> {
    active().and_then(|t| t.ctor(js))
}

/// The route struct's domain constants. Without an installation the documented
/// conventions apply (an unconfigured process emits no constructor anyway).
pub fn domain() -> &'static RouteDomain {
    match active() {
        Some(t) => t.domain(),
        None => {
            static FALLBACK: OnceLock<RouteDomain> = OnceLock::new();
            FALLBACK.get_or_init(RouteDomain::default)
        }
    }
}

/// `[[route_struct.fields]]` as installed (empty without an installation).
pub fn fields() -> &'static [RouteField] {
    active().map(|t| t.fields()).unwrap_or(&[])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{RouteConstructorEntry, RouteConstructorsConfig};

    fn cfg_with(ctors: Vec<RouteConstructorEntry>) -> TranslateConfig {
        let mut cfg = TranslateConfig::defaults();
        cfg.route_constructors = RouteConstructorsConfig {
            constructors: ctors,
        };
        cfg
    }

    #[test]
    fn defaults_have_no_constructors() {
        let t = RouteCtors::from_config(&TranslateConfig::defaults());
        assert!(t.ctor("newRoute").is_none());
        assert!(t.warnings.is_empty());
    }

    #[test]
    fn shapes_parse_and_unknown_ones_warn() {
        let t = RouteCtors::from_config(&cfg_with(vec![
            RouteConstructorEntry {
                js_name: "newRoute".into(),
                ctor: "new_route".into(),
                shape: "route".into(),
            },
            RouteConstructorEntry {
                js_name: "odd".into(),
                ctor: "odd".into(),
                shape: "nope".into(),
            },
            RouteConstructorEntry {
                js_name: "noCtor".into(),
                ctor: String::new(),
                shape: "msg".into(),
            },
        ]));
        let c = t.ctor("newRoute").unwrap();
        assert_eq!(c.shape, CtorShape::Route);
        assert_eq!(c.ctor, "new_route");
        assert!(t.ctor("odd").is_none());
        assert!(t.ctor("noCtor").is_none());
        assert_eq!(t.warnings.len(), 2);
    }

    #[test]
    fn domain_fields_come_from_route_struct() {
        let mut cfg = TranslateConfig::defaults();
        cfg.route_struct.suspend_route = -7;
        cfg.route_struct.default_delay_ms = 42;
        let t = RouteCtors::from_config(&cfg);
        assert_eq!(t.domain().suspend_route, -7);
        assert_eq!(t.domain().default_delay_ms, 42);
        assert_eq!(t.domain().ms_to_unit_divisor, 1000);
    }

    #[test]
    fn delay_inline_needs_no_ctor_name() {
        let t = RouteCtors::from_config(&cfg_with(vec![RouteConstructorEntry {
            js_name: "newDelayShort".into(),
            ctor: String::new(),
            shape: "delay_inline".into(),
        }]));
        assert!(t.ctor("newDelayShort").is_some());
        assert!(t.warnings.is_empty());
    }
}
