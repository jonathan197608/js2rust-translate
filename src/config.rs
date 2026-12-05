//! config.rs — TranslateConfig: the single configuration entry point.
//!
//! Deserialized from `js2rust.toml`. Project-specific data — the host-function
//! knowledge base, the schema path and projection root type, the entry fn
//! names, the Route field table and the gate naming lists — lives in that
//! file. The built-in defaults carry only project-agnostic conventions
//! (`data/` corpus root, `func` / `routes` translate dirs, `js/` host-lib dir,
//! generated file names).

use serde::Deserialize;

/// What kind of corpus file we are translating — determines the entry
/// function shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FileKind {
    /// `data/routes/*.js` — entry is `export async function route(code, ...)`.
    #[default]
    Route,
    /// `data/func/*.js` — entry is `async function main(req)` (implicit).
    Func,
}

// ============================================================================
// Config model (subset of js2rust.toml wired into the pipeline)
// ============================================================================

/// Top-level configuration.
#[derive(Debug, Clone, Deserialize)]
pub struct TranslateConfig {
    #[serde(default)]
    pub corpus: CorpusConfig,
    #[serde(default)]
    pub schema: SchemaConfig,
    #[serde(default)]
    pub output: OutputConfig,
    #[serde(default)]
    pub entry: EntryConfig,
    #[serde(default)]
    pub route_struct: RouteStructConfig,
    #[serde(default)]
    pub gate: GateConfig,
    #[serde(default)]
    pub host: HostConfig,
    #[serde(default)]
    pub runtime_globals: RuntimeGlobalsConfig,
    #[serde(default)]
    pub constants: ConstantsConfig,
    #[serde(default)]
    pub inline_libraries: InlineLibrariesConfig,
    #[serde(default)]
    pub route_constructors: RouteConstructorsConfig,
    #[serde(default)]
    pub template_builder: TemplateBuilderConfig,
    /// S2 typed-entry gray-release list: named entry functions whose typed
    /// binding (from the phase-1 inference artifacts) is deserialized into a
    /// generated struct instead of a dynamic `serde_json::Value`, and whose
    /// error channel switches to `Result<T, JsError>`. Empty by default —
    /// the emitter output stays byte-identical unless a function is listed.
    #[serde(default)]
    pub typed_entries: std::collections::BTreeMap<String, TypedEntrySpec>,
}

/// One gray-released typed entry (S2).
#[derive(Debug, Clone, Deserialize)]
pub struct TypedEntrySpec {
    /// Unique fn name (symbol table naming), e.g. `routes_171_5b7eb_route`.
    pub binding: String,
    /// Rust struct ident generated at the top of the fn's file,
    /// e.g. `Route171Extra`.
    pub ident: String,
    /// JS field name -> Rust field type, e.g. `route = "Option<String>"`.
    /// Entry-JSON fields are always optional (missing keys deserialize to
    /// None), so scalar fields read `Option<..>`.
    pub fields: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct CorpusConfig {
    /// JS corpus root directory (relative to the config file's directory).
    pub root: String,
    /// JS subdirectories whose files get translated (routes/, func/).
    /// Accepts the legacy key name `subdirs` for backward compatibility.
    #[serde(alias = "subdirs")]
    pub translate_dirs: Vec<String>,
    /// dir → kind mapping used for FileKind decisions.
    pub kinds: Vec<CorpusKind>,
    /// Module alias → corpus-relative file path, resolving the project's
    /// `import { x } from "ModuleName"` statements to real files.
    pub aliases: Vec<ModuleAlias>,
    /// Kind name meaning "func-like": its files carry an implicit entry fn
    /// (`main(req)`) and every other kind is route-like (`route(code, ...)`).
    /// Matched case-insensitively against `[[corpus.kinds]] kind`.
    pub func_kind: String,
    /// Struct-name prefix for corpus paths outside every configured kind.
    pub other_prefix: String,
    /// B1: corpus files whose top-level functions are translated into
    /// `gen/js/<module>.rs` instead of being dropped or gated as entries.
    ///
    /// A lib source has no entry function — every top-level `function` is an
    /// item, translated independently (per-function fallback: a fn whose body
    /// does not translate simply stays out of the module, and its handwritten
    /// body in `corpus_lib.rs` keeps serving callers).
    ///
    /// The migration is incremental on purpose: `["js/redis.js"]` in B1,
    /// one more file per phase. Empty (the default) means "no lib layer" and
    /// leaves the generated tree byte-identical to before.
    #[serde(default)]
    pub lib_files: Vec<String>,
    /// v3: alias derivation exceptions — lib file path → import alias.
    /// Default alias is `Pascal(file-basename) + "Pub"` (`js/sync.js` →
    /// `SyncPub`); only names breaking that convention are spelled.
    #[serde(default)]
    pub alias_overrides: std::collections::BTreeMap<String, String>,
    /// Legacy N50 opt-in: restore the corpus dir from the sibling
    /// `<root>.zip` when it holds no `.js` file. The default `false` runs
    /// the fail-closed presence check instead (`corpus_present_check`): a
    /// missing/emptied corpus is a hard error naming the configured root,
    /// and a stray `<root>.zip` is never silently extracted. Only projects
    /// still shipping the corpus as a zip (the pre-direct-corpus layout)
    /// set this to `true`.
    #[serde(default)]
    pub restore_archive: bool,
}

/// One `[[corpus.aliases]]` entry: an import module name → its file.
#[derive(Debug, Clone, Deserialize)]
pub struct ModuleAlias {
    /// Import specifier as written in JS, e.g. `"SyncPub"`.
    pub alias: String,
    /// Path relative to the corpus root, e.g. `"js/sync.js"`.
    pub path: String,
}

/// One `[[corpus.kinds]]` entry: directory prefix → file kind.
#[derive(Debug, Clone, Deserialize)]
pub struct CorpusKind {
    /// Directory name (relative to corpus root), e.g. "func".
    pub dir: String,
    /// Kind name, e.g. "Func" or "Route".
    pub kind: String,
    /// Struct-name prefix generated types of this kind receive
    /// (`Route104` / `Func104`). Empty = the kind name.
    #[serde(default)]
    pub prefix: String,
}

impl CorpusConfig {
    /// v3: derive `aliases` from `lib_files` (`Pascal(basename) + "Pub"`)
    /// unless `alias_overrides` spells the import name. A lib file's import
    /// alias is a convention, not project data.
    pub fn resolve_aliases(&mut self) {
        if self.aliases.is_empty() {
            self.aliases = self
                .lib_files
                .iter()
                .map(|path| {
                    let base = path.rsplit(['/', '\\']).next().unwrap_or(path);
                    let base = base.strip_suffix(".js").unwrap_or(base);
                    let pascal: String = base
                        .split(['_', '-'])
                        .filter(|w| !w.is_empty())
                        .map(|w| {
                            let mut cs = w.chars();
                            match cs.next() {
                                Some(c) => c.to_uppercase().collect::<String>() + cs.as_str(),
                                None => String::new(),
                            }
                        })
                        .collect();
                    ModuleAlias {
                        alias: self
                            .alias_overrides
                            .get(path)
                            .cloned()
                            .unwrap_or_else(|| format!("{pascal}Pub")),
                        path: path.clone(),
                    }
                })
                .collect();
        }
    }

    /// Every directory to scan: translate dirs followed by the parent dirs
    /// of `aliases` paths (host-library sources are reached through imports,
    /// so an alias's directory must be in the symbol table).
    pub fn scan_dirs(&self) -> Vec<&str> {
        let mut dirs: Vec<&str> = self.translate_dirs.iter().map(|s| s.as_str()).collect();
        for path in &self.aliases {
            let dir = path.path.split('/').next().unwrap_or("");
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
        dirs
    }

    /// FileKind for a rel_path (e.g. "func/create_sms.js"), or None when the
    /// file lives outside any configured kind (host-lib dirs, unknown dirs).
    ///
    /// Which kind name means `Func` is `[corpus] func_kind`; every other kind
    /// is route-like.
    pub fn kind_of(&self, rel_path: &str) -> Option<FileKind> {
        for k in &self.kinds {
            let prefix = format!("{}/", k.dir);
            if rel_path.starts_with(&prefix) {
                return Some(if k.kind.eq_ignore_ascii_case(&self.func_kind) {
                    FileKind::Func
                } else {
                    FileKind::Route
                });
            }
        }
        None
    }

    /// The configured kind name for a rel_path (the `manifest.json` `kind`
    /// field), or None outside every configured kind.
    pub fn kind_name_of(&self, rel_path: &str) -> Option<&str> {
        self.kinds
            .iter()
            .find(|k| {
                rel_path.starts_with(&format!("{}/", k.dir))
                    || rel_path.starts_with(&format!("{}\\", k.dir))
            })
            .map(|k| k.kind.as_str())
    }

    /// The module subdirectory name for a rel_path (its kind's dir name).
    pub fn module_of(&self, rel_path: &str) -> Option<&str> {
        self.kinds
            .iter()
            .find(|k| rel_path.starts_with(&format!("{}/", k.dir)))
            .map(|k| k.dir.as_str())
    }

    /// Whether the file belongs to a Func kind.
    pub fn is_func(&self, rel_path: &str) -> bool {
        self.kind_of(rel_path) == Some(FileKind::Func)
    }

    /// Whether the file belongs to a Route kind.
    pub fn is_route(&self, rel_path: &str) -> bool {
        self.kind_of(rel_path) == Some(FileKind::Route)
    }
}

/// GraphQL schema settings. Both the schema path and the projection root type
/// are project data: they default to empty and must come from `js2rust.toml`.
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct SchemaConfig {
    /// GraphQL schema file path (relative to the config file's directory).
    pub path: String,
    /// Whether projection tree validation is enabled.
    pub projection_enabled: bool,
    /// Projection root type name (e.g. a project's query root type).
    pub root_type: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct OutputConfig {
    /// Output directory (relative to the config file's directory).
    pub dir: String,
    /// Generated file names (mode = "single").
    pub gen_file: String,
    pub types_file: String,
    pub dispatch_file: String,
    /// Hand-written helpers file (may be null in projects without one).
    pub handlers_file: Option<String>,
    /// S5: run rustfmt over every generated .rs file after the pipeline
    /// (normalizes body formatting; doubles as an early syntax gate).
    /// Non-fatal when rustfmt is unavailable. Default: true.
    pub rustfmt: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct EntryConfig {
    /// Entry function name for Route-kind files (default "route").
    pub route_name: String,
    /// Entry function name for Func-kind files (default "main").
    pub func_name: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct RouteStructConfig {
    /// Rust type name of the route struct: the generated definition, its
    /// `impl` block, the `Struct` host returns and the translator's `::new_*`
    /// calls all render this name. Project data (`[route_struct] name`).
    pub name: String,
    /// Route struct field table — drives the generated struct definition and
    /// its constructors in gen.rs, and the inline literal the `delay_inline`
    /// constructor shape emits. Project data (`[[route_struct.fields]]`);
    /// empty by default.
    pub fields: Vec<RouteField>,
    /// Rust type of the `route` field (`"i8"` by convention). The translator
    /// narrows JS numbers to it at the constructor boundary.
    pub route_field_type: String,
    /// Rust type of the `delay` field (`"i32"` by convention) — the stored
    /// unit is `ms_to_unit_divisor`-converted.
    pub delay_field_type: String,
    /// Divisor converting the JS millisecond delay into the stored delay unit
    /// (1000 = milliseconds → seconds).
    pub ms_to_unit_divisor: i64,
    /// Delay the `msg_delay_opt` shape substitutes when the JS call omits it.
    pub default_delay_ms: i64,
    /// Delay the generated delay constructor substitutes for a negative
    /// argument.
    pub negative_delay_fallback_ms: i64,
    /// Route value meaning "stay" (-1 by convention): the delay/msg shapes
    /// and the generated constructors hard-code it.
    pub suspend_route: i64,
    /// Route value meaning "success message" (-2 by convention).
    pub success_route: i64,
}

impl Default for RouteStructConfig {
    fn default() -> Self {
        RouteStructConfig {
            name: default_route_struct_name(),
            fields: Vec::new(),
            route_field_type: "i8".to_string(),
            delay_field_type: "i32".to_string(),
            ms_to_unit_divisor: 1000,
            default_delay_ms: 86_400_000,
            negative_delay_fallback_ms: 3_600_000,
            suspend_route: -1,
            success_route: -2,
        }
    }
}

/// `[route_constructors]` — the project's route-builder DSL functions
/// (`newRoute`, `newMsg`, …). Not standard JS: the translation lowers each to
/// a generated `Route` constructor call, picked by the entry's `shape`.
/// Project data; empty by default.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RouteConstructorsConfig {
    #[serde(default)]
    pub constructors: Vec<RouteConstructorEntry>,
}

/// One `[[route_constructors.constructors]]` entry.
#[derive(Debug, Clone, Deserialize)]
pub struct RouteConstructorEntry {
    /// JS fn name as written in the corpus, e.g. `newDelay`.
    pub js_name: String,
    /// The `impl` method it lowers to, e.g. `new_delay`. (`delay_inline`
    /// ignores it — that shape emits a struct literal instead.)
    #[serde(default)]
    pub ctor: String,
    /// Emission shape — see [`crate::route_ctors::CtorShape`]:
    /// `route` | `msg` | `msg_delay_opt` | `msg_delay` | `delay` |
    /// `delay_inline`.
    pub shape: String,
}

/// `[template_builder]` — a library class whose instances are stateless
/// string-template builders (`const t = new TemplateFunc(); t.list(...)`).
/// The crates own the three lowering shapes; the class name, its method names
/// and the corpus fn behind `stringify` are project data. Disabled by default
/// (an empty `ctor` disables the table, so an unconfigured process translates
/// no builder call).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct TemplateBuilderConfig {
    /// Constructor name as called in the corpus (`new <ctor>()`).
    pub ctor: String,
    /// Method concatenating a callback's result over an array argument.
    pub list_method: String,
    /// Method yielding a callback's result only when a condition is truthy.
    pub cond_method: String,
    /// Method recursively escaping every string of an object argument.
    pub stringify_method: String,
    /// `src/corpus_lib.rs` fn behind `stringify_method`: takes `&dyn Host`
    /// then the object, returns the escaped object.
    pub stringify_fn: String,
    /// Method yielding a callback's fragment only when at least one of the
    /// fragments its callback guarded was kept (`template.clearIf(cb)`).
    /// Empty disables this shape alone; the other three keep working.
    pub clear_method: String,
    /// The counting receiver's own conditional method, as called inside a
    /// `clear_method` callback (`clearFunc.if(cond, cb)`). Empty disables
    /// the `clear_method` shape (a callback whose only purpose is to call it
    /// cannot be lowered without knowing its name).
    pub clear_if_method: String,
}

/// Default route struct name — kept as a convention so a project that does not
/// rename it needs no `[route_struct] name`.
fn default_route_struct_name() -> String {
    "Route".to_string()
}

/// `[runtime_globals]` — identifiers the JS runtime injects into every file
/// (neither standard JS syntax nor declared in the source): a request-code
/// parameter, a preview flag, etc. Project data; empty by default.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RuntimeGlobalsConfig {
    #[serde(default)]
    pub globals: Vec<RuntimeGlobalEntry>,
}

/// One `[[runtime_globals.globals]]` entry.
#[derive(Debug, Clone, Deserialize)]
pub struct RuntimeGlobalEntry {
    /// Identifier as written in JS, e.g. `code`.
    pub js_name: String,
    /// Rust expression it lowers to, e.g. `code` or `host.is_preview()`.
    pub rust_expr: String,
    /// JsType variant name used for the lowered value, e.g. `Str`, `Bool`.
    pub js_type: String,
    /// Category: `param` (an entry-signature parameter name — also accepted by
    /// the entry gates), `global` (runtime-injected value), `keyword`
    /// (reserved; JS language keywords stay in the translator).
    #[serde(default)]
    pub kind: String,
}

/// `[constants]` — project constants resolved by name at translation time.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ConstantsConfig {
    /// `[[constants.time]]` — uppercase name → millisecond value; emitted as
    /// the numeric literal wherever the name appears.
    #[serde(default)]
    pub time: Vec<TimeConstant>,
}

/// One `[[constants.time]]` entry.
#[derive(Debug, Clone, Deserialize)]
pub struct TimeConstant {
    /// Constant name as written in JS, e.g. `DAY_MS`.
    pub name: String,
    /// Value in milliseconds.
    pub ms: i64,
}

/// `[inline_libraries]` — JS library functions the translator inlines as Rust
/// code instead of lowering to a Host call (their logic needs to inspect the
/// caller's local JSON, which a Host boundary cannot express). Mechanism lives
/// in the crate; the table is project data. Empty by default.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct InlineLibrariesConfig {
    #[serde(default)]
    pub functions: Vec<InlineFunctionEntry>,
}

/// One `[[inline_libraries.functions]]` entry. `inline_kind` picks the emitter;
/// `config` is the kind-specific payload (parsed by `inline_libraries.rs`).
#[derive(Debug, Clone, Deserialize)]
pub struct InlineFunctionEntry {
    /// JS function name as written at the call site, e.g. `getOperatorFromExtra`.
    pub js_name: String,
    /// Emitter selector: `field_extract` | `iter_callback`.
    pub inline_kind: String,
    /// Kind-specific payload. `None` only when the entry carries no payload.
    #[serde(default)]
    pub config: Option<toml::Value>,
}

/// `field_extract` payload — bind N locals from fields of one JSON parameter.
#[derive(Debug, Clone, Deserialize)]
pub struct FieldExtractConfig {
    /// Name of the JSON parameter in the source library (e.g. `extra`). The
    /// call site's first argument must be a bare identifier with this name.
    pub param_name: String,
    #[serde(default)]
    pub bindings: Vec<FieldBindingConfig>,
}

/// One extracted local: `<call_var>_<local_suffix>`.
#[derive(Debug, Clone, Deserialize)]
pub struct FieldBindingConfig {
    /// Suffix appended to the variable the call was assigned to.
    pub local_suffix: String,
    /// JSON field names tried in priority order (first non-empty wins).
    #[serde(default)]
    pub json_fields: Vec<String>,
    /// Fallback value when every field is missing/empty.
    #[serde(default)]
    pub default: String,
    /// When present, replaces the plain `default` with a presence test chain:
    /// the first declared field that exists picks its `value`.
    #[serde(default)]
    pub conditional_fields: Vec<ConditionalFieldConfig>,
}

/// One `conditional_fields` entry: presence of `field` selects `value`.
#[derive(Debug, Clone, Deserialize)]
pub struct ConditionalFieldConfig {
    pub field: String,
    pub value: String,
}

/// `iter_callback` payload — iterate named card fields of a raw order JSON and
/// run a callback body inline.
#[derive(Debug, Clone, Deserialize)]
pub struct IterCallbackConfig {
    /// Name of the raw JSON local to read cards from (the `load()` output local).
    pub json_param: String,
    /// Card field names iterated in order.
    #[serde(default)]
    pub phone_types: Vec<String>,
    /// Order-type values that pass the filter; empty = no filter.
    #[serde(default)]
    pub order_types: Vec<String>,
    /// Identifier that expands (spread) to `phone_types` at the call site.
    #[serde(default)]
    pub phone_type_var: String,
    /// Canonical callback parameter name in the source library. Informational:
    /// the emitter binds the callback's own parameter name (call sites vary).
    #[serde(default)]
    pub callback_param: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct GateConfig {
    /// G0: oxc parse success (keep enabled).
    pub g0_parse: bool,
    /// G1: `fields` used in load() must be static constants.
    pub g1_fields_static: bool,
    /// G2: graphql query strings must be static.
    pub g2_graphql_static: bool,
    /// G3: property coverage advisory (always passes).
    pub g3_property_coverage: bool,
    /// G4: no typeof.
    pub g4_no_typeof: bool,
    /// G5: no dynamic property keys obj[var].
    pub g5_no_dynamic_keys: bool,
    /// G6: function signatures have JSDoc.
    pub g6_jsdoc: bool,
    /// G7: module-level globals must be immutable (cross-function mutable
    /// globals are rejected).
    pub g7_immutable_globals: bool,
    /// G8: file must export a function (or match an implicit entry).
    pub g8_must_export: bool,
    /// G8 implicit entry fn names (e.g. func/ files with `async function main`).
    pub g8_implicit_entry: Vec<String>,
    /// G2 naming convention: project graphql function names.
    pub g2_graphql_fns: Vec<String>,
}

/// One `[[route_struct.fields]]` entry.
#[derive(Debug, Clone, Deserialize)]
pub struct RouteField {
    /// Field name (snake_case), e.g. "route".
    pub name: String,
    /// Rust type, e.g. "i8" or "Option<String>".
    #[serde(rename = "type")]
    pub r#type: String,
    /// Doc comment.
    pub doc: String,
    /// Semantic role consumed by the generated constructors:
    /// "route" | "remark" | "msg" | "delay" | "keep_flags" | "trace_id",
    /// or empty for extra fields (must be `Option<...>`; set to None by
    /// default in every constructor).
    #[serde(default)]
    pub semantics: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct HostConfig {
    /// v3: native surface grouped by JS source file. `[[host.helper_group]]`
    /// hoists `source`; each fn is keyed by its JS `name` (Rust name derives
    /// via `smart_snake`, `rust` spells a naming exception). Parsed form —
    /// `resolve()` flattens it into `native_functions`.
    #[serde(default)]
    pub helper_group: Vec<HelperGroup>,
    /// v3: awaited dispatch as a plain name list; method/args/ret inherit the
    /// native row of the same name. Parsed form — `resolve()` expands it.
    #[serde(default)]
    pub awaited: Vec<String>,
    /// v3: genuine deviations from the inheritance rules (`ret`, `from`).
    #[serde(default)]
    pub awaited_overrides: Vec<AwaitedOverride>,
    /// Table-driven call lowerings: a JS fn name mapped onto a sync Host
    /// method or a generated helper, so corpus names live in config instead
    /// of hardcoded ladder arms in the Rust translator. `kind`/`target`
    /// default to the native row's layer/name (`resolve()` fills them).
    #[serde(default)]
    pub call_mappings: Vec<CallMappingEntry>,
    /// Names treated as host fns even though they are absent from
    /// the native surface (lowered by the translator rather than called).
    #[serde(default)]
    pub extra_is_host: Vec<String>,
    /// H7: the corpus files that DECLARE the host surface, relative to the
    /// corpus root (`[corpus] root`). Each `/** @function NAME */` block in
    /// them is a host fn by definition — `data/js/rust.js` is the only such
    /// file in this project.
    ///
    /// This is the *arbiter* of "what is a host", as opposed to `source =`
    /// on a native entry, which records only "where the corpus last saw this
    /// name being called". `async.js` / `sync.js` / `util.js` are the
    /// corpus's own JS library — they call `graphql`, `save`, `redisGet`,
    /// and are themselves translatable — so a name whose `source` is
    /// `async.js` is NOT thereby a host primitive.
    ///
    /// Empty = no declaration file: the surface is taken from
    /// the native table alone (pre-H7 behaviour).
    #[serde(default = "default_host_decl_files")]
    pub decl_files: Vec<String>,
    /// N28: identifiers the corpus references but never defines, lowered to
    /// `host.global_get("<name>")` (R3: runtime-provided environment facts).
    /// Everything not listed here keeps the fail-closed unresolved-ident
    /// error.
    #[serde(default)]
    pub free_global_reads: Vec<String>,

    // ---- resolved (filled by `resolve()`; tests may populate directly) ----
    /// The flattened native surface (input to `merged_host_fns`).
    #[serde(skip)]
    pub native_functions: Vec<NativeFnEntry>,
    /// Await-position host dispatch entries expanded from `awaited`.
    #[serde(skip)]
    pub awaited_calls: Vec<AwaitedCallEntry>,
}

/// One `[[host.helper_group]]`: functions sharing a JS source module.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelperGroup {
    /// JS source module every fn of the group comes from (diagnostics).
    pub source: String,
    /// The group's functions, in Host-trait emission order.
    #[serde(default)]
    pub functions: Vec<NativeFnV3>,
}

/// One function inside a `[[host.native_group]]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeFnV3 {
    /// JS camelCase name — the row's key. Host-only primitives (never called
    /// from JS) use their Rust name here; it derives to itself.
    pub name: String,
    /// Rust method name override (naming exception). Absent = `smart_snake`.
    #[serde(default)]
    pub rust: Option<String>,
    /// Argument type names: Str/Num/Bool/OptStr/OptNum/OptBool/JsonLit/
    /// JsonProj/Json/Extra. The JS-call-boundary marshalling — NOT derivable
    /// from `sig` (Rust types lose JsonLit-vs-Str / Optionality).
    #[serde(default)]
    pub args: Vec<String>,
    /// Return type name. lib rows derive it from `sig`; primitive rows spell
    /// it (no sig to derive from).
    #[serde(default)]
    pub ret: Option<String>,
    /// Whether the method is async. lib rows derive it from `sig` (returns
    /// `Result<_, String>`); spell only genuine deviations (a sync fn
    /// returning Result).
    #[serde(default)]
    pub r#async: Option<bool>,
    /// Section header text (emitted before this fn in the Host trait;
    /// primitive rows only — the trait renderer skips lib rows).
    #[serde(default)]
    pub section: Option<String>,
    /// Doc comment lines (consumed by the Host trait render; lib rows never).
    #[serde(default)]
    pub doc: Vec<String>,
    /// Host trait parameter names (primitive rows only).
    #[serde(default)]
    pub params: Vec<String>,
    /// B1: the Rust signature a `lib` fn keeps when its JS body is translated
    /// into `gen/js/<module>.rs`, spliced verbatim into the emitted
    /// `pub async fn`. Presence is also what makes the row `lib` layer.
    #[serde(default)]
    pub sig: Option<String>,
    /// Bridge module path for a jsrt builtin, e.g. `date::year`.
    #[serde(default)]
    pub jsrt_path: Option<String>,
    /// Per-entry time-zone offset (seconds east of UTC) for jsrt builtins
    /// whose signature takes one. Presence is the signal.
    #[serde(default)]
    pub tz_offset_sec: Option<i64>,
    /// B1: which Rust value stands for the JS `null` of an OPTIONAL
    /// non-nullable parameter (`absent_sentinels = { seconds = 0 }`).
    #[serde(default)]
    pub absent_sentinels: std::collections::BTreeMap<String, toml::Value>,
    /// Whether this fn counts as a host fn for callee resolution. Defaults
    /// to `true`; rows that only carry marshalling metadata spell `false`.
    #[serde(default)]
    pub is_host: Option<bool>,
}

/// One `[[host.awaited_overrides]]` entry: a deviation from the awaited
/// inheritance rules.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AwaitedOverride {
    /// The awaited JS fn name (must be in `[host] awaited`).
    pub name: String,
    /// Return type override (differs from the native row's).
    #[serde(default)]
    pub ret: Option<String>,
    /// Diagnostic source-module label override (differs from the native
    /// row's; feeds error messages only, never generated code).
    #[serde(default)]
    pub from: Option<String>,
}

/// `smart_snake`: camelCase → snake_case with acronym handling.
/// `AIStatus → ai_status`, `sendSMS → send_sms`, `531Order → 531_order`,
/// `getPushAIValue → get_push_ai_value`. The 7 corpus names this does NOT
/// derive (`eval`, `AINotify`, …) spell an explicit `rust` override.
pub fn smart_snake(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::with_capacity(chars.len() + 4);
    for (i, &c) in chars.iter().enumerate() {
        if c == '.' {
            out.push('_');
            continue;
        }
        if c.is_ascii_uppercase() {
            let prev = if i == 0 { None } else { Some(chars[i - 1]) };
            let next = chars.get(i + 1).copied();
            let starts_word = matches!(prev, Some(p) if p.is_ascii_lowercase() || p.is_ascii_digit())
                || (matches!(prev, Some(p) if p.is_ascii_uppercase())
                    && next.is_some_and(|n| n.is_ascii_lowercase()));
            if starts_word && !out.is_empty() && !out.ends_with('_') {
                out.push('_');
            }
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// The `ret` name a lib row's `sig` implies (`Result<T, String>` unwraps to
/// `T`'s mapping). Fail-closed: an unmapped type is a config error.
fn ret_from_sig(sig: &str, struct_name: &str) -> Result<String, String> {
    let ret = sig.split("->").nth(1).unwrap_or("").trim();
    let inner = ret
        .strip_prefix("Result<")
        .and_then(|s| {
            s.strip_suffix(", String>")
                .or_else(|| s.strip_suffix(",String>"))
        })
        .map(str::trim)
        .unwrap_or(ret);
    let mapped = match inner {
        "serde_json::Value" => "Json",
        "bool" => "Bool",
        "()" => "Unit",
        "String" => "Str",
        "Vec<String>" => "VecStr",
        "i64" | "i32" => "Num",
        "f64" => "F64",
        "Option<String>" => "OptStr",
        "Option<serde_json::Value>" => "OptJson",
        other if other == struct_name => "Struct",
        other => {
            return Err(format!(
                "native sig `{sig}`: cannot derive a ret name for `{other}` \
                 -- spell `ret` explicitly"
            ));
        }
    };
    Ok(mapped.to_string())
}

/// Whether a lib row's `sig` implies an async fn (`Result<_, String>`
/// return — the N25 law: sync lib ret = plain T).
fn sig_is_async(sig: &str) -> bool {
    sig.split("->").nth(1).unwrap_or("").contains("Result<")
}

impl HostConfig {
    /// Flatten the v3 parsed form into the resolved tables the rest of the
    /// translator consumes. Idempotent from the raw form; a no-op when the
    /// raw form is empty (tests constructing the resolved fields directly).
    pub fn resolve(&mut self, struct_name: &str) -> Result<(), String> {
        if self.helper_group.is_empty() && self.awaited.is_empty() {
            return Ok(());
        }
        let mut fns: Vec<NativeFnEntry> = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        for g in &self.helper_group {
            for f in &g.functions {
                let rust = f.rust.clone().unwrap_or_else(|| smart_snake(&f.name));
                if !seen.insert(rust.clone()) {
                    return Err(format!("native `{}`: duplicate rust name `{rust}`", f.name));
                }
                let layer = if f.jsrt_path.is_some() {
                    "jsrt"
                } else if f.sig.is_some() {
                    "lib"
                } else {
                    "primitive"
                };
                let ret = match (&f.ret, &f.sig) {
                    (Some(r), _) => r.clone(),
                    (None, Some(sig)) => ret_from_sig(sig, struct_name)?,
                    (None, None) => {
                        return Err(format!("native `{}`: primitive row needs `ret`", f.name));
                    }
                };
                let is_async = f
                    .r#async
                    .unwrap_or_else(|| f.sig.as_deref().is_some_and(sig_is_async));
                fns.push(NativeFnEntry {
                    js_name: Some(f.name.clone()),
                    rust_name: rust,
                    source: g.source.clone(),
                    args: f.args.clone(),
                    ret,
                    r#async: is_async,
                    section: f.section.clone(),
                    doc: f.doc.clone(),
                    params: f.params.clone(),
                    is_host: f.is_host.unwrap_or(true),
                    layer: (layer != "primitive").then(|| layer.to_string()),
                    jsrt_path: f.jsrt_path.clone(),
                    tz_offset_sec: f.tz_offset_sec,
                    sig: f.sig.clone(),
                    absent_sentinels: f.absent_sentinels.clone(),
                });
            }
        }
        // Awaited dispatch: one name per row, everything inherited.
        let mut awaited_calls = Vec::with_capacity(self.awaited.len());
        for name in &self.awaited {
            let nat = fns
                .iter()
                .find(|e| e.js_name.as_deref() == Some(name.as_str()))
                .ok_or_else(|| format!("[host] awaited `{name}`: no native row"))?;
            let o = self.awaited_overrides.iter().find(|o| &o.name == name);
            awaited_calls.push(AwaitedCallEntry {
                js_name: name.clone(),
                method: nat.rust_name.clone(),
                args: Vec::new(),
                ret: o.and_then(|o| o.ret.clone()),
                from: match o.and_then(|o| o.from.clone()) {
                    Some(f) => f,
                    None => nat.source.clone(),
                },
            });
        }
        for o in &self.awaited_overrides {
            if !self.awaited.iter().any(|n| n == &o.name) {
                return Err(format!(
                    "[host] awaited_overrides `{}`: not in the awaited list",
                    o.name
                ));
            }
        }
        // Call mappings: kind defaults to the native row's layer; target to
        // the native row's rust name (special kinds keep an empty target).
        for m in &mut self.call_mappings {
            let nat = fns
                .iter()
                .find(|e| e.js_name.as_deref() == Some(m.js.as_str()));
            if m.kind.is_empty() {
                let layer = nat
                    .ok_or_else(|| {
                        format!(
                            "[host] call_mappings `{}`: spell `kind` (no native row)",
                            m.js
                        )
                    })?
                    .layer
                    .as_deref()
                    .unwrap_or("primitive");
                m.kind = match layer {
                    "lib" => "lib",
                    "jsrt" => "jsrt",
                    _ => "host",
                }
                .to_string();
            }
            if m.target.is_empty() && matches!(m.kind.as_str(), "host" | "lib" | "jsrt") {
                m.target = match nat {
                    Some(e) => e.rust_name.clone(),
                    None => smart_snake(&m.js),
                };
            }
        }
        self.native_functions = fns;
        self.awaited_calls = awaited_calls;
        self.helper_group.clear();
        self.awaited.clear();
        self.awaited_overrides.clear();
        Ok(())
    }
}

/// One `[[host.call_mappings]]` entry: a plain (non-awaited) JS call and how
/// the Rust translator lowers it.
#[derive(Debug, Clone, Deserialize)]
pub struct CallMappingEntry {
    /// JS function name as called in the corpus (camelCase). v3 spells it
    /// as `name`; `js` is the legacy spelling (both accepted).
    #[serde(alias = "name")]
    pub js: String,
    /// `host` — a sync method on the `Host` trait (`target` is its
    /// `rust_name`; argument kinds come from that fn's native entry unless
    /// overridden below). `helper` — a plain fn of the generated module
    /// (`target` is its path; every argument is coerced to `&str`). `lib` —
    /// a fn of the corpus-owned `src/corpus_lib.rs` (mounted into gen.rs;
    /// `target` is its name; the generated call passes the `&dyn Host`
    /// first when the mapping declares host args). `json_stringify` /
    /// `json_is_empty_object` / `case_insensitive_includes` — self-contained
    /// emitters (see `CallKind` in `host_table`); no `target`.
    /// `host_cb_ref` — an async Host method (`target`) whose first argument
    /// is a callback fn passed BY NAME. Empty = derive from the native row's
    /// layer (`resolve()`); special kinds must spell it.
    #[serde(default)]
    pub kind: String,
    /// Host method name, helper fn name, or corpus_lib fn name. Empty for
    /// the self-contained emitter kinds, or when it equals the native row's
    /// rust name (`resolve()` fills the latter).
    #[serde(default)]
    pub target: String,
    /// `JsType` variant name of the call's value (`Str`/`Num`/`Bool`/`Json`/
    /// `Unit`/...). `Unit` emits a statement block.
    pub ret: String,
    /// Optional per-mapping argument kinds (`Str`/`Num`/`Bool`/`OptStr`/
    /// `OptNum`/`OptBool`/`JsonLit`/`JsonProj`/`Json`), overriding the
    /// host fn's `native_functions` entry. Empty/absent = derive from the
    /// entry (host kind) or no args.
    #[serde(default)]
    pub args: Vec<String>,
    /// `pair_split` only: how the returned object splits into locals —
    /// `[[host.call_mappings.parts]]`, one entry per local.
    #[serde(default)]
    pub parts: Vec<SplitPartEntry>,
    /// `pair_split` only: name of the module-level `const <name> = {...}`
    /// whose JSON text the first argument may reference, and which a local
    /// of the same name may be bound from.
    #[serde(default)]
    pub literal_const: String,
}

/// One local of a `pair_split` call result.
#[derive(Debug, Clone, Deserialize)]
pub struct SplitPartEntry {
    /// Local-name suffix appended to the JS variable name (`_input`).
    pub suffix: String,
    /// JSON key inside the returned object (`input`).
    pub key: String,
    /// `vec_str` — a JSON array of strings, unpacked into `Vec<String>`
    /// (`.length` reads the length); `json` — the raw value, `Null` when the
    /// key is absent.
    pub kind: String,
}

/// One `[[host.awaited_calls]]` entry: an awaited JS library fn and how the
/// Rust translator dispatches it to the Host trait.
#[derive(Debug, Clone, Deserialize)]
pub struct AwaitedCallEntry {
    /// JS camelCase library fn name.
    pub js_name: String,
    /// Rust method on the `Host` trait.
    pub method: String,
    /// Argument kinds: Str/Num/Bool/JsonLit/OptStr/OptNum/OptBool/JsonProj/
    /// Json/Extra. Absent = take the `native_functions` row's `args` (they are
    /// the same thing in all but a handful of rows, where the awaited
    /// marshalling genuinely differs).
    #[serde(default)]
    pub args: Vec<String>,
    /// `JsType` variant name of the returned value (Bool/Json/OptStr/Num/...).
    /// Absent = take the `native_functions` row's `ret`; spell it only where the
    /// JS wrapper's value type differs from the trait method's return.
    #[serde(default)]
    pub ret: Option<String>,
    /// JS source module the fn comes from (doc comment only).
    #[serde(default)]
    pub from: String,
}

/// H7: what the declaration files say about the host surface.
#[derive(Debug, Clone, Default)]
pub struct DeclaredSurface {
    /// `@function` names with no body → the trait methods the corpus needs.
    pub hosts: Vec<crate::host_decl::HostDecl>,
    /// `@function` names the declaring file also implements → library code.
    pub shadowed: Vec<crate::host_decl::ShadowedByName>,
}

/// The project's host functions, assembled from three sources (M2a + M2b):
///
/// 1. **project rows** — `[[host.native_functions]]`, in file order. A row that
///    omits a field takes the declaration-derived value for it. This is where
///    every *override* lives (`DynArgs`, `AsyncTrue`, a section header, a
///    `lib` layer) — things a JSDoc block cannot state.
/// 2. **declaration-derived rows** — every body-less `@function` block in
///    `[host] decl_files` (`host_decl::derived_rows`). These fill in fields a
///    project row leaves unstated, and add a whole row for a declared name the
///    table does not list at all.
/// 3. **bridge built-ins** — the `jsrt` layer's JS builtins, mechanism not
///    project data (`js2rust_bridge::host_registry`), appended last.
///
/// `decl_source` is the declaration file's text (`None` = derive nothing: the
/// project rows and the built-ins alone).
///
/// The merge is *additive*, never destructive: a project row always wins, and
/// the declaration file can only describe a row more fully, not rewrite it.
pub fn merged_host_fns(project: &[NativeFnEntry], decl_source: Option<&str>) -> Vec<NativeFnEntry> {
    let parsed: BridgeRegistry = toml::from_str(js2rust_bridge::host_registry::JSRT_HOST_FNS_TOML)
        .expect("bridge jsrt host registry: built-in TOML must parse");
    let builtin = parsed.native_functions;
    let derived: Vec<crate::host_decl::HostRow> = decl_source
        .map(crate::host_decl::derived_rows)
        .unwrap_or_default();

    let mut out: Vec<NativeFnEntry> = project
        .iter()
        .map(|e| fill_from_decl(e, &derived))
        .collect();
    // The built-ins join *before* the derived rows are matched, so a
    // declaration the bridge already implements (`isValidCode` ->
    // `is_valid_code`) is recognised and not duplicated as a primitive. They
    // land at the end of the table just the same: the sort below is stable
    // and nothing here reorders `project`.
    let builtin_at = out.len();
    out.extend(builtin);
    // Declarations the table does not list at all become rows — that is what
    // makes the declaration file the source of truth for the trait surface.
    // They are inserted between the project rows and the built-ins.
    let mut derived_rows: Vec<NativeFnEntry> = Vec::new();
    for d in &derived {
        let known = out
            .iter()
            .any(|e| d.matches_row(&e.rust_name, e.js_name.as_deref()));
        if !known {
            derived_rows.push(derived_only(d));
        }
    }
    let builtin_tail: Vec<NativeFnEntry> = out.split_off(builtin_at);
    out.extend(derived_rows);
    out.extend(builtin_tail);

    let mut seen: Vec<String> = Vec::new();
    out.retain(|e| {
        if seen.iter().any(|s| s == &e.rust_name) {
            return false;
        }
        seen.push(e.rust_name.clone());
        true
    });
    out
}

/// A project row with the declaration-derived values filled into it.
///
/// Only fields the row does **not** state are taken from the declaration: an
/// explicit `args`/`ret` in `js2rust.toml` is the project's
/// decision (a `DynArgs` marshalling, a `Promise<>`-less body, an override) and
/// stays untouched.
fn fill_from_decl(entry: &NativeFnEntry, derived: &[crate::host_decl::HostRow]) -> NativeFnEntry {
    let Some(d) = derived
        .iter()
        .find(|d| d.matches_row(&entry.rust_name, entry.js_name.as_deref()))
    else {
        return entry.clone();
    };
    let mut out = entry.clone();
    // A row that spells its own `js_name` keeps it (an empty string = "no JS
    // name", which is also a decision); only an absent one is derived.
    if out.js_name.is_none() {
        out.js_name = d.js_name_differs().then(|| d.js_name.clone());
    }
    if out.args.is_empty() {
        out.args = d.args.clone();
    }
    if out.ret.is_empty() {
        out.ret = d.ret.clone();
    }
    if out.doc.is_empty() {
        out.doc = d.doc.clone();
    }
    if out.params.is_empty() {
        out.params = d.params.clone();
    }
    out
}

/// The row a declaration alone produces (no project overrides): everything a
/// block cannot state takes the `[[host.native_functions]]` default.
fn derived_only(d: &crate::host_decl::HostRow) -> NativeFnEntry {
    NativeFnEntry {
        js_name: d.js_name_differs().then(|| d.js_name.clone()),
        rust_name: d.rust_name.clone(),
        source: "decl".to_string(),
        args: d.args.clone(),
        ret: d.ret.clone(),
        r#async: d.is_async,
        section: None,
        doc: d.doc.clone(),
        params: d.params.clone(),
        is_host: true,
        layer: None,
        jsrt_path: None,
        tz_offset_sec: None,
        sig: None,
        absent_sentinels: std::collections::BTreeMap::new(),
    }
}

#[derive(Deserialize)]
struct BridgeRegistry {
    #[serde(default)]
    native_functions: Vec<NativeFnEntry>,
}

/// One host function entry from `[[host.native_functions]]`.
/// Field names mirror `host_table::NativeFn` (empty/missing fields fall back
/// to that type's defaults).
#[derive(Debug, Clone, Deserialize)]
pub struct NativeFnEntry {
    /// JS camelCase name (empty string = None, no JS name).
    #[serde(default)]
    pub js_name: Option<String>,
    /// snake_case Rust method name.
    pub rust_name: String,
    /// JS source module.
    pub source: String,
    /// Argument type names: Str/Num/Bool/OptStr/OptNum/OptBool/JsonLit/
    /// JsonProj/Json/Extra.
    #[serde(default)]
    pub args: Vec<String>,
    /// Return type name: Bool/Num/Str/OptStr/Json/Unit/Struct/F64/VecStr/
    /// OptJson. `Struct` renders as the `[route_struct] name` type.
    pub ret: String,
    /// Whether the method is async (await in JS).
    #[serde(default)]
    pub r#async: bool,
    /// Section header text (emitted before this fn in the Host trait).
    pub section: Option<String>,
    /// Doc comment lines.
    #[serde(default)]
    pub doc: Vec<String>,
    /// Host trait parameter names.
    #[serde(default)]
    pub params: Vec<String>,
    /// Whether this fn counts as a host fn for callee resolution.
    ///
    /// Defaults to `true`: a `[[host.native_functions]]` row is, by definition,
    /// part of the host surface. Only the handful of rows that exist purely to
    /// carry marshalling metadata for a non-host name spell `is_host = false`.
    #[serde(default = "default_true")]
    pub is_host: bool,
    /// Which layer implements this fn (see `DESIGN_host_minimization.md` §3.1):
    /// `primitive` (default — a `Host` trait method), `jsrt` (the bridge's JS
    /// builtins, emitted as `js2rust_bridge::jsrt::<jsrt_path>`) or `lib`
    /// (the project's `corpus_lib`, emitted as `corpus_lib::<rust_name>(host, ..)`).
    #[serde(default)]
    pub layer: Option<String>,
    /// Bridge module path for `layer = "jsrt"`, e.g. `date::year`. Required
    /// there: `rust_name` stays the flat name the row is keyed by.
    #[serde(default)]
    pub jsrt_path: Option<String>,
    /// Per-entry time-zone offset (seconds east of UTC), for `layer = "jsrt"`
    /// builtins whose signature takes one. **Presence is the signal**: a
    /// declared value (even `0`) appends the argument; omitting the field
    /// means the builtin is zone-free (`date_to_iso`, `parse`, `milli`).
    #[serde(default)]
    pub tz_offset_sec: Option<i64>,
    /// B1: the Rust signature a `layer = "lib"` fn keeps when its JS body is
    /// translated into `gen/js/<module>.rs`, e.g.
    /// `"(host: &dyn Host, key: &str, seconds: i64) -> Result<bool, String>"`.
    ///
    /// Spliced verbatim into the emitted `pub async fn`, which is what makes
    /// `corpus_lib`'s existing callers compile unchanged (the function-level
    /// facade re-exports the generated item under the same name). Required for
    /// a fn that lives in a `[corpus] lib_files` source; unused otherwise —
    /// `args`/`ret` describe the JS call boundary, which is a different thing
    /// (they say how a *route* marshals an argument into this fn, not what
    /// the fn's own Rust signature is).
    #[serde(default)]
    pub sig: Option<String>,
    /// B1: which Rust value stands for the JS `null` of an OPTIONAL parameter.
    ///
    /// JS expresses "was this argument passed?" as `x !== null` (the parameter
    /// has a `= null` default), but a preserved Rust signature may declare a
    /// non-nullable type — `seconds: i64`. Answering that test structurally
    /// (`i64` is never null → `!(false)`) is a tautology that silently kills
    /// the other branch, and no sentinel can be inferred from the types.
    ///
    /// So the corpus declares it: `absent_sentinels = { seconds = 0 }` means
    /// "the Rust caller passes 0 to say 'not provided'", and the lib layer
    /// lowers `seconds !== null` to `seconds != 0` / `seconds === null` to
    /// `seconds == 0`.
    ///
    /// The value is rendered as a Rust literal of the param's DECLARED type
    /// (integer -> bare integer, string -> quoted literal, float -> `0.0`), so
    /// the common cases read naturally in the config. A TOML type that cannot
    /// be compared against the declared param type (`seconds = "0"`) is a
    /// config error naming both sides. Only non-nullable params may declare
    /// one: `Option<T>` and `serde_json::Value` already answer null
    /// structurally.
    ///
    /// Only consulted for `[corpus] lib_files` sources; a param that tests
    /// null without an entry here fails its function (no guessing).
    #[serde(default)]
    pub absent_sentinels: std::collections::BTreeMap<String, toml::Value>,
}

fn default_true() -> bool {
    true
}

// ============================================================================
// Defaults
// ============================================================================

fn default_corpus_root() -> String {
    "data".to_string()
}
fn default_translate_dirs() -> Vec<String> {
    vec!["func".into(), "routes".into()]
}
fn default_host_decl_files() -> Vec<String> {
    vec!["js/rust.js".into()]
}
fn default_kinds() -> Vec<CorpusKind> {
    vec![
        CorpusKind {
            dir: "func".into(),
            kind: "Func".into(),
            prefix: String::new(),
        },
        CorpusKind {
            dir: "routes".into(),
            kind: "Route".into(),
            prefix: String::new(),
        },
    ]
}
fn default_schema_path() -> String {
    String::new()
}
fn default_root_type() -> String {
    String::new()
}
fn default_output_dir() -> String {
    "output".to_string()
}
fn default_gen_file() -> String {
    "gen.rs".to_string()
}
fn default_types_file() -> String {
    "types.rs".to_string()
}
fn default_dispatch_file() -> String {
    "dispatch.rs".to_string()
}
fn default_entry_route_name() -> String {
    "route".to_string()
}
fn default_entry_func_name() -> String {
    "main".to_string()
}

fn default_gate() -> GateConfig {
    GateConfig {
        g0_parse: true,
        g1_fields_static: true,
        g2_graphql_static: true,
        g3_property_coverage: true,
        g4_no_typeof: true,
        g5_no_dynamic_keys: true,
        g6_jsdoc: true,
        g7_immutable_globals: true,
        g8_must_export: true,
        // Entry names and the project's GraphQL fn list are project data:
        // they come from js2rust.toml, never from the crate defaults.
        g8_implicit_entry: Vec::new(),
        g2_graphql_fns: Vec::new(),
    }
}

impl Default for GateConfig {
    fn default() -> Self {
        default_gate()
    }
}

impl Default for CorpusConfig {
    fn default() -> Self {
        CorpusConfig {
            root: default_corpus_root(),
            translate_dirs: default_translate_dirs(),
            kinds: default_kinds(),
            aliases: Vec::new(),
            func_kind: "Func".to_string(),
            other_prefix: "Js".to_string(),
            lib_files: Vec::new(),
            alias_overrides: Default::default(),
            restore_archive: false,
        }
    }
}

impl Default for SchemaConfig {
    fn default() -> Self {
        SchemaConfig {
            path: default_schema_path(),
            projection_enabled: true,
            root_type: default_root_type(),
        }
    }
}

impl Default for OutputConfig {
    fn default() -> Self {
        OutputConfig {
            dir: default_output_dir(),
            gen_file: default_gen_file(),
            types_file: default_types_file(),
            dispatch_file: default_dispatch_file(),
            handlers_file: Some("handlers.rs".to_string()),
            rustfmt: true,
        }
    }
}

impl Default for EntryConfig {
    fn default() -> Self {
        EntryConfig {
            route_name: default_entry_route_name(),
            func_name: default_entry_func_name(),
        }
    }
}

impl Default for TranslateConfig {
    fn default() -> Self {
        Self::defaults()
    }
}

impl TranslateConfig {
    /// Built-in defaults (project-agnostic conventions only; every
    /// project-specific value comes from `js2rust.toml`).
    pub fn defaults() -> Self {
        TranslateConfig {
            corpus: CorpusConfig::default(),
            schema: SchemaConfig::default(),
            output: OutputConfig::default(),
            entry: EntryConfig::default(),
            route_struct: RouteStructConfig::default(),
            gate: GateConfig::default(),
            host: HostConfig::default(),
            runtime_globals: RuntimeGlobalsConfig::default(),
            constants: ConstantsConfig::default(),
            inline_libraries: InlineLibrariesConfig::default(),
            route_constructors: RouteConstructorsConfig::default(),
            template_builder: TemplateBuilderConfig::default(),
            typed_entries: std::collections::BTreeMap::new(),
        }
    }

    /// Load a `js2rust.toml` file. Missing keys fall back to defaults.
    /// Returns an error if the file cannot be read or parsed as TOML.
    pub fn load(path: impl AsRef<std::path::Path>) -> Result<Self, String> {
        let content = std::fs::read_to_string(path.as_ref())
            .map_err(|e| format!("Failed to read config {}: {}", path.as_ref().display(), e))?;
        let mut cfg: TranslateConfig = toml::from_str(&content)
            .map_err(|e| format!("Failed to parse config {}: {}", path.as_ref().display(), e))?;
        // v3 derivations (see crates/docs/archive/PLAN_toml_slimming.md): the parsed form is
        // minimal; these fills make the resolved config identical to what the
        // expanded tables used to spell.
        cfg.corpus.resolve_aliases();
        cfg.host.resolve(&cfg.route_struct.name)?;
        for c in &mut cfg.route_constructors.constructors {
            if c.ctor.is_empty() && c.shape != "delay_inline" {
                c.ctor = smart_snake(&c.js_name);
            }
        }
        for f in &mut cfg.route_struct.fields {
            if f.semantics.is_empty() {
                f.semantics = f.name.clone();
            }
        }
        Ok(cfg)
    }

    /// Resolve a path relative to the config file's base directory.
    /// Relative paths in the config are interpreted relative to the
    /// directory containing the config file (or the CWD when using defaults).
    /// H7: the host surface declared by the corpus's declaration files.
    ///
    /// Reads every `[host] decl_files` entry (relative to the corpus root) and
    /// returns the `@function` names that file does **not** implement — see
    /// [`crate::host_decl::surface`]. A `@function` block plus a function body
    /// in the same file is corpus library code (`async.js::graphql`), not a
    /// host fn, and lands in `shadowed` instead.
    ///
    /// A missing file is a hard error: silently falling back to
    /// `native_functions` would restore the "every call site is a host"
    /// assumption this replaces.
    pub fn declared_host_fns(&self, base_dir: &std::path::Path) -> Result<DeclaredSurface, String> {
        let sources = self.decl_sources(base_dir)?;
        let mut surface = DeclaredSurface::default();
        let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for src in &sources {
            let one = crate::host_decl::surface(src);
            for h in one.hosts {
                if seen.insert(h.name.clone()) {
                    surface.hosts.push(h);
                }
            }
            surface.shadowed.extend(one.shadowed);
        }
        Ok(surface)
    }

    /// The declaration files' text, in `[host] decl_files` order.
    ///
    /// M2b: this is the source the primitive host rows are *derived* from, so
    /// it is read once per call and handed to [`merged_host_fns`].
    pub fn decl_sources(&self, base_dir: &std::path::Path) -> Result<Vec<String>, String> {
        let mut out: Vec<String> = Vec::new();
        for rel in &self.host.decl_files {
            let path = self.resolve(base_dir, &format!("{}/{}", self.corpus.root, rel));
            let src = std::fs::read_to_string(&path).map_err(|e| {
                format!(
                    "[host] decl_files: cannot read `{}` ({}): {e}",
                    path.display(),
                    rel
                )
            })?;
            out.push(src);
        }
        Ok(out)
    }

    /// H7: compare the declared surface with the `native_functions` table.
    /// Empty result = the table and the declaration file agree.
    pub fn host_declaration_mismatches(
        &self,
        base_dir: &std::path::Path,
    ) -> Result<Vec<crate::host_decl::Mismatch>, String> {
        let surface = self.declared_host_fns(base_dir)?;
        if surface.hosts.is_empty() && surface.shadowed.is_empty() {
            return Ok(Vec::new());
        }
        let sources = self.decl_sources(base_dir)?;
        let decl_text: String = sources.join("\n");
        let entries: Vec<(String, String, Option<String>)> =
            merged_host_fns(&self.host.native_functions, Some(&decl_text))
                .iter()
                .map(|f| {
                    (
                        f.rust_name.clone(),
                        f.layer.clone().unwrap_or_else(|| "primitive".to_string()),
                        f.js_name.clone().filter(|s| !s.is_empty()),
                    )
                })
                .collect();
        Ok(crate::host_decl::cross_check(
            &surface.hosts,
            &surface.shadowed,
            &entries,
        ))
    }

    /// P2 (PLAN_init_jsdoc.md §7): JSDoc ⇄ table consistency. For every
    /// name documented by a `@function` block in `decl_files` **or**
    /// `lib_files` that also has a *project* table row, check arity (error),
    /// await semantics (error) and parameter labels (warning).
    ///
    /// Scope notes: only project rows are compared — rows derived from the
    /// same JSDoc (`M2b` primitives) and bridge builtins trivially agree or
    /// have no JSDoc at all; a name with no project row is the existing
    /// `cross_check`'s jurisdiction (existence), not this one's.
    pub fn jsdoc_consistency_drifts(
        &self,
        base_dir: &std::path::Path,
    ) -> Result<Vec<crate::host_decl::Mismatch>, String> {
        // All documented names across decl + lib files, first block wins
        // (same dedupe rule as `parse_blocks`).
        let mut sources = self.decl_sources(base_dir)?;
        for rel in &self.corpus.lib_files {
            let path = self.resolve(base_dir, &format!("{}/{}", self.corpus.root, rel));
            let src = std::fs::read_to_string(&path).map_err(|e| {
                format!(
                    "[corpus] lib_files: cannot read `{}` ({}): {e}",
                    path.display(),
                    rel
                )
            })?;
            sources.push(src);
        }
        let mut seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let mut rows: Vec<crate::host_decl::HostRow> = Vec::new();
        for src in &sources {
            for r in crate::host_decl::jsdoc_rows(src) {
                if seen.insert(r.js_name.clone()) {
                    rows.push(r);
                }
            }
        }

        // Project rows only, projected onto the config-agnostic view.
        let entries: Vec<crate::host_decl::TableRow<'_>> = self
            .host
            .native_functions
            .iter()
            .map(|e| crate::host_decl::TableRow {
                name: e.js_name.as_deref().unwrap_or(&e.rust_name),
                args: &e.args,
                params: &e.params,
                is_async: e.r#async,
            })
            .collect();
        Ok(crate::host_decl::consistency_check(&rows, &entries))
    }

    pub fn resolve(&self, base_dir: &std::path::Path, rel: &str) -> std::path::PathBuf {
        let p = std::path::Path::new(rel);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            base_dir.join(p)
        }
    }
}

// ============================================================================
// TranslateReport
// ============================================================================

/// Structured summary of a `translate_all` run.
#[derive(Debug, Clone)]
pub struct TranslateReport {
    pub total_js_files: usize,
    pub gate_pass: usize,
    pub gate_fail: usize,
    pub rust_translated: usize,
    /// Files the Rust tier could not translate and that were therefore
    /// dropped from the dispatch table (§13: no fallback tier).
    pub untranslated: usize,
    pub types_structs: usize,
    pub dispatch_routes: usize,
    pub dispatch_funcs: usize,
    pub generated_files: Vec<String>,
    pub schema_gaps: Vec<(String, String)>,
}

impl std::fmt::Display for TranslateReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "=== Translation Report ===")?;
        writeln!(f, "  JS files: {}", self.total_js_files)?;
        writeln!(
            f,
            "  Gate: {} pass / {} fail",
            self.gate_pass, self.gate_fail
        )?;
        writeln!(f, "  Rust translated: {}", self.rust_translated)?;
        writeln!(f, "  Dropped (untranslated): {}", self.untranslated)?;
        writeln!(f, "  types.rs structs: {}", self.types_structs)?;
        writeln!(
            f,
            "  dispatch: {} routes + {} funcs",
            self.dispatch_routes, self.dispatch_funcs
        )?;
        if !self.schema_gaps.is_empty() {
            writeln!(f, "  schema gaps:")?;
            for (parent, field) in &self.schema_gaps {
                writeln!(f, "    {}.{}", parent, field)?;
            }
        }
        Ok(())
    }
}
