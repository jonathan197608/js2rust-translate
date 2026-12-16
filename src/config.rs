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
    /// M3 emission batch: switch EVERY entry's error channel to
    /// `Result<T, JsError>`. Independent of `typed_entries` (which re-emits
    /// a destructured binding as a struct): the channel switch alone keeps
    /// the body byte-compatible because every legacy `Err(String)` site
    /// converts in through `From<String> for JsError` at the `?`/return
    /// boundary. Default false (byte-identical emission until enabled).
    #[serde(default)]
    pub emission: EmissionConfig,
}

/// M3 emission knobs. Default keeps the historical String error channel.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct EmissionConfig {
    /// Route/func entries AND their hoisted helpers carry
    /// `Result<T, JsError>` when true.
    pub js_error_channel: bool,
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
    /// Rust type, e.g. "i8" or "Option<String>". Type-zero (batch 4f): may
    /// be left empty for the `route`/`delay` fields — their types are
    /// generator invariants (`route_field_type` / `Option<delay_field_type>`,
    /// the ctor signature and `DelayInline` literal force the match). Every
    /// other field is declared host-struct ABI (the JS corpus never sees
    /// `keep_flags`/`trace_id`) and must spell its type.
    #[serde(rename = "type", default)]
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
    /// S3d pilot: JS parameter NAMES whose derived ABI takes their facts
    /// struct (`extra: &S_<owner>_<param>`) instead of the dynamic `&Value`
    /// carrier. Per-row flip switch, same family as `ret_boundary_struct` /
    /// `ret_transport`: the STRUCT IDENTITY comes from the typing artifact
    /// (D-12's naming), never from toml — this list only names the params to
    /// flip. The row must be sig-less (facts-derived) and SYNC (the awaited
    /// marshalling path has no struct arm yet); a param flips only when its
    /// facts type is `Obj(S_..)` AND every evidenced field under it is
    /// Option-shaped (a required field would make `from_value`'s
    /// unwrap_or_default default the WHOLE struct and falsify JS
    /// member-missing reads).
    #[serde(default)]
    pub param_structs: Vec<String>,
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

/// The stage-B typing facts a lib row's signature can be derived from
/// (batch 4b). One entry per unique fn owner: the parameter names/types and
/// the return Ty exactly as `sv_typing.json` carries them.
///
/// The derivation is the P9 external-contract path: the types came from the
/// inference over the fn's own body and call sites, and the sig text is
/// rendered from them by the P8 boundary-carrier mapping (`Object` /
/// `Vec<⊥>` → `serde_json::Value` — a dynamic value passes the call
/// boundary; it never types an internal slot).
#[derive(Debug, Default, Clone)]
pub struct LibFacts {
    /// unique owner (e.g. `js_redis_redis_set`) -> (params, ret, is_async).
    pub entries: std::collections::BTreeMap<String, LibFnFacts>,
}

/// One function's typing facts: parameter list in declaration order and the
/// return type (the Ty strings from the typing artifact, verbatim).
#[derive(Debug, Default, Clone)]
pub struct LibFnFacts {
    pub params: Vec<(String, String)>,
    pub ret: String,
    pub is_async: bool,
    /// S3d: this fn's field-evidence rows (`extra.a: Option<String>`),
    /// straight from the artifact (name = the dotted path from the
    /// binding root) — the param-struct flip validates a candidate
    /// param's members here (the all-Option rule).
    pub fields: Vec<(String, String)>,
}

impl LibFacts {
    /// Load from a `sv_typing.json` artifact. A missing/unparsable file is
    /// `Ok(default)` — the toml `sig` stays the contract then (the facts are
    /// an override in favour, never a hard dependency of `load`).
    pub fn load(path: &std::path::Path) -> Result<Self, String> {
        let raw =
            std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        let v: serde_json::Value =
            serde_json::from_str(&raw).map_err(|e| format!("parse {}: {e}", path.display()))?;
        let mut out = Self::default();
        let Some(fns) = v.get("functions").and_then(|f| f.as_array()) else {
            return Ok(out);
        };
        for f in fns {
            let Some(owner) = f.get("fn").and_then(|x| x.as_str()) else {
                continue;
            };
            let mut params = Vec::new();
            if let Some(arr) = f.get("params").and_then(|x| x.as_array()) {
                for p in arr {
                    let name = p.get("name").and_then(|x| x.as_str()).unwrap_or("");
                    let ty = p.get("ty").and_then(|x| x.as_str()).unwrap_or("");
                    params.push((name.to_string(), ty.to_string()));
                }
            }
            let ret = f.get("ret").and_then(|x| x.as_str()).unwrap_or("()");
            let is_async = f.get("async").and_then(|x| x.as_bool()).unwrap_or(false);
            let mut fields = Vec::new();
            if let Some(arr) = f.get("fields").and_then(|x| x.as_array()) {
                for rec in arr {
                    let name = rec.get("name").and_then(|x| x.as_str()).unwrap_or("");
                    let ty = rec.get("ty").and_then(|x| x.as_str()).unwrap_or("");
                    if !name.is_empty() && !ty.is_empty() {
                        fields.push((name.to_string(), ty.to_string()));
                    }
                }
            }
            out.entries.insert(
                owner.to_string(),
                LibFnFacts {
                    params,
                    ret: ret.to_string(),
                    is_async,
                    fields,
                },
            );
        }
        Ok(out)
    }

    /// The typing Ty of a lib parameter → its Rust boundary type (P8).
    /// Scalars map directly; dynamic-shape facts map to the P8 default
    /// carrier `&serde_json::Value` (4b-4: OBJECT/VEC-BOTTOM shapes at a
    /// function boundary are keyed JSON values; the historical TEXT rows
    /// that carry `&str` + a from_str decode stay declared in toml until
    /// the ABI unification decision). `Obj(S_..)` shaped facts take the
    /// same carrier — the shape is a projection detail, not a boundary
    /// contract. ELEMENT-TYPED arrays (4b-7: `Vec<String>`/`Vec<Object>`)
    /// ride the TEXT bus — `&str` with a JSON-text body — which is uniform
    /// across every historical row (redis key lists, eop/template literal
    /// payloads, snapshot projection inputs), so the carrier IS derivable
    /// there, unlike the bottom-shape free choice.
    pub fn rust_param_ty(ty: &str) -> Option<&'static str> {
        Some(match ty {
            "String" => "&str",
            "Option<String>" => "Option<&str>",
            "i64" => "i64",
            "Option<i64>" => "Option<i64>",
            "f64" => "f64",
            "bool" => "bool",
            "Object" | "_vec-bottom" | "Vec<⊥>" | "Option<⊥>" => "&serde_json::Value",
            "Option<Object>" | "Option<Vec<Object>>" => "Option<&serde_json::Value>",
            "Vec<String>" | "Vec<Object>" => "&str",
            t if t.starts_with("Obj(") || t.starts_with("Vec<Obj(") => "&serde_json::Value",
            _ => return None,
        })
    }

    /// The typing Ty of a lib parameter → the awaited-call marshalling kind
    /// (the `args` list: Str/Num/OptStr/OptNum/...). Same scope as
    /// [`Self::rust_param_ty`]: scalars and the dynamic carrier
    /// (`JsonRef` = the N23c by-reference Value form); `None` = keep the
    /// toml row. Element-typed arrays (4b-7) default to `JsonLit` — the
    /// array serializes to JSON text on the TEXT bus — which is what a
    /// majority of the historical rows spell (redis/eop/template); rows
    /// whose call sites pass a different shape (a bare `Str` local, a
    /// `JsonProj` subtree) keep their spelled `args`, which always win.
    pub fn marshalling_kind(ty: &str) -> Option<&'static str> {
        Some(match ty {
            "String" => "Str",
            "Option<String>" => "OptStr",
            "i64" => "Num",
            "Option<i64>" => "OptNum",
            "f64" => "F64",
            "bool" => "Bool",
            "Object" | "_vec-bottom" | "Vec<⊥>" | "Option<⊥>" => "JsonRef",
            "Option<Object>" | "Option<Vec<Object>>" => "JsonRef",
            "Vec<String>" | "Vec<Object>" => "JsonLit",
            t if t.starts_with("Obj(") || t.starts_with("Vec<Obj(") => "JsonRef",
            _ => return None,
        })
    }

    /// The typing Ty of a lib return → its Rust boundary type (P8). The
    /// dynamic carrier is `serde_json::Value`; `⊥` is no fact (`None`).
    /// S2 (2026-12-15): an Obj-shaped ret KEEPS its struct name — the
    /// boundary is static and the P3-3a `ret_boundary_struct` channel
    /// carries the consumer side (the earlier 4b-7 flattening of
    /// `Obj(S_..)` to the dynamic carrier was the intermediate state; the
    /// zero-Value red line retires it). The ANONYMOUS shapes (`Object`,
    /// `Vec<Object>`, bottoms) stay dynamic — they carry no struct
    /// identity. A row whose toml ABI spells the NON-optional `Value`
    /// while the facts say `Option<..>` is a B1 nullability disagreement
    /// (4d worklist) — the mapping exists so drychecks surface it as
    /// DIFF, not as a missing mapping; retirement requires a spelled match.
    pub fn rust_ret_ty(ty: &str) -> Option<String> {
        Some(match ty {
            "String" => "String".to_string(),
            "Option<String>" => "Option<String>".to_string(),
            "i64" => "i64".to_string(),
            "Option<i64>" => "Option<i64>".to_string(),
            "f64" => "f64".to_string(),
            "bool" => "bool".to_string(),
            "Object" | "_vec-bottom" | "Vec<⊥>" | "Option<⊥>" | "Vec<Object>" => {
                "serde_json::Value".to_string()
            }
            "Option<Object>" | "Option<Vec<Object>>" => "Option<serde_json::Value>".to_string(),
            "Vec<String>" => "Vec<String>".to_string(),
            // P0-4b: an optional string-list return — sampleAIOfferList's
            // sampled-or-null shape (null when the product is out of draw
            // quota / the AI query failed; the typed list otherwise).
            "Option<Vec<String>>" => "Option<Vec<String>>".to_string(),
            "()" => "()".to_string(),
            t => {
                if let Some(inner) = t
                    .strip_prefix("Option<Obj(")
                    .and_then(|s| s.strip_suffix(")>"))
                {
                    return Some(format!("Option<{inner}>"));
                }
                if let Some(inner) = t
                    .strip_prefix("Vec<Obj(")
                    .and_then(|s| s.strip_suffix(")>"))
                {
                    return Some(format!("Vec<{inner}>"));
                }
                // A BARE `Obj(S_..)` keeps the dynamic carrier for now: the
                // lib emitter fail-closes a bare struct ret (no zero value
                // for JS implicit-undefined fall-off — lib_fn's parse_sig
                // admits only `Option<S_..>`), so deriving the bare name
                // would drop the row's whole call graph (S2A's
                // getOperatorFromExtra cascade). It opens with an implicit-
                // return analysis on the emitter side.
                if t.starts_with("Obj(") {
                    return Some("serde_json::Value".to_string());
                }
                // A conflict marker / exotic shape is un-derivable — fail
                // closed, never a silent `()` (4b-7).
                return None;
            }
        })
    }
}

/// The snake case of the TYPING TOOL (`sv-typing`), which owns the
/// `sv_typing.json` owner keys — `js_<module>_<fn>`. Distinct from the
/// translator's [`smart_snake`] (the rust-name rule) on digit+uppercase
/// runs: `B2XOrder` is `b2x_order` here (an upper cuts only when the next
/// char is lowercase, or after a lowercase), while the rust-name rule also
/// splits after a digit (`b2_x_order`). The two disagree on exactly that
/// shape; using the rust-name rule for owner lookups made `fillB2XOrder`
/// miss its facts (its old `rust` alias matching by luck, 4b-8). Verified
/// against every helper_group row: this rule hits all 129 rows that have
/// facts and misses only the 12 primitives/builtins that have none.
fn owner_snake(name: &str) -> String {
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
            let starts_word = prev.is_some_and(|p| p.is_ascii_lowercase())
                || (prev.is_some_and(|p| p.is_ascii_uppercase() || p.is_ascii_digit())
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

/// The typing-artifact owner of a helper_group row: `js_<module>_<js_name>`,
/// where `<module>` is the symbol-table module of the group's source file
/// (`js/redis.js` → `js_redis`) and `<js_name>` the row's JS function name
/// snake-cased. The facts are keyed by the JS-side symbol, NOT by the row's
/// `rust` rename (4b-5: `genVerifyCode` → `gen_verify_code_str` rename but
/// facts `js_util_gen_verify_code`) — using the rename made those rows look
/// fact-less. The casing rule is the TYPING tool's ([`owner_snake`]), not
/// the rust-name `smart_snake` (4b-8: `fillB2XOrder` facts live under
/// `fill_b2x_order`).
fn lib_owner_of(g: &HelperGroup, js_name: &str) -> String {
    let module = g
        .source
        .rsplit('/')
        .next()
        .unwrap_or(&g.source)
        .trim_end_matches(".js");
    format!("js_{}_{}", owner_snake(module), owner_snake(js_name))
}

/// Derive one lib row's `sig` text from the typing facts (batch 4b, P9),
/// returning the sig and the awaited-call marshalling kinds together — both
/// come from the same facts and a derived row must never carry a sig whose
/// marshalling the args cannot express.
///
/// The rendered grammar is what `parse_sig` consumes today:
/// `(host: &dyn Host, <name>: <ty>, ...) -> <ret>` — a `Result<_, String>`
/// return exactly when the JS fn is async (a fallible boundary), matching
/// the toml rows' long-standing convention. Param Rust types take the
/// scalar-only P8 mapping (dynamic shapes are un-derivable until the
/// marshal-table wiring: the toml rows carry both conventions for them).
fn derive_sig(
    facts: &LibFacts,
    owner: &str,
    js_name: &str,
    census: Option<&crate::callsite_scan::CallSiteShapes>,
    param_structs: &[String],
) -> Result<(String, Vec<String>, Vec<String>), String> {
    let f = facts
        .entries
        .get(owner)
        .ok_or_else(|| format!("no typing facts for `{js_name}` (owner {owner})",))?;

    /// S3d pilot: the flip decision for one flagged param. `Some(struct`);
    /// name)` when the facts type is `Obj(S_..)` AND every evidenced field
    /// under the param root is Option-shaped; `None` keeps the dynamic
    /// carrier (a note on stderr says why).
    fn struct_flip(f: &LibFnFacts, js_name: &str, name: &str) -> Option<String> {
        let ty = f
            .params
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, t)| t.as_str())?;
        let s = ty
            .strip_prefix("Obj(")
            .and_then(|s| s.strip_suffix(')'))?
            .trim()
            .to_string();
        if s.is_empty() {
            return None;
        }
        let prefix = format!("{name}.");
        let under: Vec<&(String, String)> = f
            .fields
            .iter()
            .filter(|(n, _)| n.starts_with(&prefix))
            .collect();
        if under.is_empty() {
            eprintln!(
                "note: native `{js_name}` param `{name}` keeps &Value (no field evidence named {s})"
            );
            return None;
        }
        if let Some((bad, ty)) = under.iter().find(|(_, ty)| !ty.starts_with("Option<")) {
            eprintln!(
                "note: native `{js_name}` param `{name}` keeps &Value (field `{bad}` is `{ty}` — a \
                 required member would default the whole struct on from_value and falsify JS reads)"
            );
            return None;
        }
        Some(s)
    }

    let mut params = String::from("(host: &dyn Host");
    let mut kinds = Vec::new();
    // S3d: the flipped struct names, INDEX-ALIGNED to `kinds` (empty
    // string = not flipped) — the call-site marshalling and the types.rs
    // appendix read this list by position.
    let mut structs = Vec::new();
    let omitting = census.and_then(|c| c.shapes(js_name));
    for (i, (name, ty)) in f.params.iter().enumerate() {
        // S3d: a flagged param with a complete all-Option shape takes its
        // struct name — `&S_<owner>_<param>`, marshalling `StructRef`
        // (call sites deserialize; the body rehydrates a Value local).
        if let Some(struct_name) = param_structs
            .iter()
            .find(|n| n.as_str() == name.as_str())
            .and_then(|n| struct_flip(f, js_name, n))
        {
            let escaped = if rust_keywords().contains(&name.as_str()) {
                format!("r#{name}")
            } else {
                name.clone()
            };
            params.push_str(&format!(", {escaped}: &{struct_name}"));
            kinds.push("StructRef".to_string());
            structs.push(struct_name);
            continue;
        }
        structs.push(String::new());
        let rt = LibFacts::rust_param_ty(ty).ok_or_else(|| {
            format!("param `{name}` has un-derivable type `{ty}` — spell `sig` or a JSDoc",)
        })?;
        let raw_kind = LibFacts::marshalling_kind(ty)
            .ok_or_else(|| format!("param `{name}` has un-derivable marshalling for `{ty}`",))?;
        // P2-c: a scalar slot some call site OMITS takes the falsy-default
        // Opt kind ("" / 0) — the omission contract the typing facts cannot
        // see (a passed String does not disprove an omitted site; the
        // rollback of P2-b is exactly this). Bool is exempt (its Opt-
        // default is `true`, not the JS falsy false — spelling stays).
        let kind: &str = match omitting.filter(|_| raw_kind == "Str" || raw_kind == "Num") {
            Some(fs) if fs.slot_omitted(i) => {
                if raw_kind == "Str" {
                    "OptStr"
                } else {
                    "OptNum"
                }
            }
            _ => raw_kind,
        };
        // The sig text's param name is the JS-side name (lib_param_name
        // compares it verbatim against the fn's own parameter list); a Rust
        // keyword is escaped.
        let escaped = if rust_keywords().contains(&name.as_str()) {
            format!("r#{name}")
        } else {
            name.clone()
        };
        params.push_str(&format!(", {escaped}: {rt}"));
        kinds.push(kind.to_string());
    }
    params.push(')');
    let ret = if f.is_async {
        let inner = LibFacts::rust_ret_ty(&f.ret).ok_or_else(|| {
            format!(
                "return type `{}` is un-derivable — spell `sig` or a JSDoc",
                f.ret
            )
        })?;
        format!(" -> Result<{inner}, String>")
    } else {
        // A sync fn returns bare (the toml convention). An absent JSON `ret`
        // already reads as `()` at load time (LibFacts::load), so an
        // un-derivable string here (a conflict marker, an exotic shape) is
        // NOT a void fn — fail closed, never a silent `()` (4b-7).
        let inner = LibFacts::rust_ret_ty(&f.ret).ok_or_else(|| {
            format!(
                "return type `{}` is un-derivable — spell `sig` or a JSDoc",
                f.ret
            )
        })?;
        format!(" -> {inner}")
    };
    Ok((format!("{params}{ret}"), kinds, structs))
}

/// P2-c: the marshalling kinds of a SIG-carrying row derive from the sig's
/// param ABI crossed with the facts' argument shape. The sig decides the
/// WIRE (`&str` text vs `&Value` by-reference vs an owned `Value`); the
/// facts shape decides, at a `&str` wire, whether the argument crosses as a
/// plain string or as serialized JSON. Flavors the `&str` wire overloads —
/// `JsonLit` (compile-time static literal) vs `JsonProj` (projection
/// subtree serialized) vs `Json` (a dynamic `Value` local serialized) vs
/// `Extra` (the route `extra` passed through raw) — are NOT decidable from
/// sig x facts; a row whose spelled flavor is one of those keeps its
/// spelled args (the P2-c callsite shape scan owns the flavor question).
fn kinds_from_sig(
    sig: &str,
    rust: &str,
    facts: &LibFacts,
    owner: &str,
    js_name: &str,
    census: Option<&crate::callsite_scan::CallSiteShapes>,
) -> Result<Vec<String>, String> {
    use crate::rust_translator::lib_fn::{LibParamTy, parse_sig};
    let parsed = parse_sig(rust, sig)?;
    let f = facts
        .entries
        .get(owner)
        .ok_or_else(|| format!("no typing facts for `{js_name}` (owner {owner})",))?;
    if f.params.len() != parsed.params.len() {
        return Err(format!(
            "sig lists {} params but facts list {} — spell `args`",
            parsed.params.len(),
            f.params.len()
        ));
    }
    let value_shaped = |ty: &str| {
        ty.starts_with("Obj(")
            || ty.starts_with("Vec<Obj(")
            || ty.starts_with("Option<Obj(")
            || matches!(
                ty,
                "Object"
                    | "Option<Object>"
                    | "Vec<Object>"
                    | "Option<Vec<Object>>"
                    | "_vec-bottom"
                    | "Vec<⊥>"
                    | "Option<⊥>"
            )
    };
    let element_text_list =
        |ty: &str| matches!(ty, "Vec<String>" | "Vec<Object>" | "Option<Vec<String>>");
    let mut kinds = Vec::with_capacity(f.params.len());
    for (idx, (p, (_, ty))) in parsed.params.iter().zip(&f.params).enumerate() {
        let kind = match p.kind {
            // P3-3c: a generic transport payload — the call sites
            // monomorphize P (turbofish), so there is no Arg marshalling
            // kind to derive. A row carrying this must be flipped WITH its
            // call-site channel; until then fail closed.
            LibParamTy::GenSer => {
                return Err(format!(
                    "param `{}` is a generic transport payload (`&P`) — its call sites \
                     monomorphize P, no Arg kind derives here",
                    p.name
                ));
            }
            // S3d pilot: a spelled-sig struct param has no facts-derived kind
            // (an explicitly spelled `&S_..` sig param needs the param_structs
            // flip channel or a spelled args entry) — fail closed here; the
            // resolve step already rejects `param_structs` on a spelled-sig
            // row, so reaching this arm means a hand-written sig names an
            // S-struct param without the channel.
            LibParamTy::StructRef => {
                return Err(format!(
                    "param `{}` is a struct param (`{}`) — the struct ABI needs the \
                     `param_structs` facts flip; a spelled sig cannot carry it yet",
                    p.name, p.ty
                ));
            }
            LibParamTy::Str => match ty.as_str() {
                "String" => "Str",
                "Option<String>" => "OptStr",
                // The `&str` wire over a VALUE-shaped argument — the call-site
                // flavor comes from the census (pure literals serialize at
                // compile time; anything else at run time; the raw `extra`
                // passes through). No census / mixed forms / unseen site —
                // fail closed, keep spelled args.
                _ if value_shaped(ty) || element_text_list(ty) => {
                    flavor_of(p.name.as_str(), idx, js_name, census)?
                }
                other => {
                    return Err(format!(
                        "param `{}` has sig `&str` but facts `{other}` — spell `args`",
                        p.name
                    ));
                }
            },
            LibParamTy::OptStr => match ty.as_str() {
                "String" | "Option<String>" => "OptStr",
                // The optional-string wire also crosses raw JSON text when
                // the argument is value-shaped (the `""` default reads as
                // the JSON-emptiness sentinel of the callee's own guard).
                _ if value_shaped(ty) => flavor_of(p.name.as_str(), idx, js_name, census)?,
                other => {
                    return Err(format!(
                        "param `{}` has sig `Option<&str>` but facts `{other}` — spell `args`",
                        p.name
                    ));
                }
            },
            LibParamTy::Num => match ty.as_str() {
                "i64" => "Num",
                // The facts' Option-ness is not the omission contract the
                // kinds must mirror (P2-b: omitted call sites leave no
                // Option constraint) — the non-optional sig ABI unwraps.
                "Option<i64>" => "Num",
                other => {
                    return Err(format!(
                        "param `{}` has sig `i64` but facts `{other}` — spell `args`",
                        p.name
                    ));
                }
            },
            LibParamTy::OptNum => match ty.as_str() {
                "i64" | "Option<i64>" => "OptNum",
                other => {
                    return Err(format!(
                        "param `{}` has sig `Option<i64>` but facts `{other}` — spell `args`",
                        p.name
                    ));
                }
            },
            LibParamTy::Float => match ty.as_str() {
                "f64" | "i64" => "Float",
                other => {
                    return Err(format!(
                        "param `{}` has sig `f64` but facts `{other}` — spell `args`",
                        p.name
                    ));
                }
            },
            LibParamTy::Bool => match ty.as_str() {
                "bool" => "Bool",
                other => {
                    return Err(format!(
                        "param `{}` has sig `bool` but facts `{other}` — spell `args`",
                        p.name
                    ));
                }
            },
            // A `&Value` / `Option<&Value>` wire: the argument crosses
            // BY REFERENCE. `Json`/`JsonProj`/`JsonRef` share the
            // by-reference emission on both call paths — the spelled
            // flavor is an alias, so the derived `JsonRef` is faithful.
            // A sig-spelled `mut param: serde_json::Value` is the OWNED
            // form instead (the callee mutates its own copy).
            LibParamTy::Json | LibParamTy::OptJson => {
                if !value_shaped(ty) {
                    return Err(format!(
                        "param `{}` has a Value wire but facts `{ty}` — spell `args`",
                        p.name
                    ));
                }
                if p.is_mut || p.ty.trim() == "serde_json::Value" {
                    "JsonOwned"
                } else if p.kind == LibParamTy::OptJson {
                    "OptJson"
                } else {
                    "JsonRef"
                }
            }
            LibParamTy::VecStr => match ty.as_str() {
                // An element-typed list on a by-value `Vec<String>` wire.
                "Vec<String>" => "JsonLit",
                other => {
                    return Err(format!(
                        "param `{}` has sig `Vec<String>` but facts `{other}` — spell `args`",
                        p.name
                    ));
                }
            },
        };
        kinds.push(kind.to_string());
    }
    Ok(kinds)
}

/// The `&str`-wire flavor decider: ONLY a pure-literal census derives the
/// compile-time `JsonLit` form; a uniformly-raw `extra` census derives
/// `Extra`. A DYNAMIC census (identifiers, member chains) errs — the
/// dynamic flavor's marshalling (`JsonProj` / `Json`) rebuilds the value
/// through the emitter's local-type dispatch and the JsonLit arm's string
/// extraction SILENTLY destroys the structure on a dynamic chain
/// (route 170 signDetail lost signAgreNo while still compiling). The row
/// keeps its spelled args there — flavor is a callsite fact the sig cannot
/// express.
fn flavor_of(
    param: &str,
    idx: usize,
    js_name: &str,
    census: Option<&crate::callsite_scan::CallSiteShapes>,
) -> Result<&'static str, String> {
    use crate::callsite_scan::CallSiteShapes;
    let shape = census
        .and_then(|c: &CallSiteShapes| c.shapes(js_name))
        .and_then(|fs| fs.slots().get(idx))
        .ok_or_else(|| {
            format!(
                "param `{param}` at an &str JSON wire: no callsite census for `{js_name}` — spell `args`"
            )
        })?;
    shape.flavor().ok_or_else(|| {
        format!(
            "param `{param}` at an &str JSON wire: dynamic or mixed callsite forms for `{js_name}` — the flavor is a callsite fact, spell `args`"
        )
    })
}

/// The Rust keywords a parameter name may collide with (the sig grammar
/// escapes them `r#`-style; the JS side keeps the bare name).
fn rust_keywords() -> &'static [&'static str] {
    &[
        "type", "match", "if", "else", "while", "for", "loop", "fn", "let", "const", "struct",
        "enum", "impl", "trait", "self", "super", "crate", "mod", "pub", "ref", "move", "return",
        "static", "dyn", "as", "in", "box",
    ]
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
///
/// P3-3a: a boundary-struct return (`Option<S_..>` / `S_..`) maps to
/// `Json` — the dispatch paths keep their Value-domain lowering while the
/// structural identity rides the parallel `ret_boundary_struct` field.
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
        "Option<Vec<String>>" => "OptVecStr",
        // S1b: an optional number — JSDoc `number|null` (getAgeFromIDCard's
        // derived ret; the spelling became reachable with Ret::OptNum).
        "Option<i64>" | "Option<i32>" | "Option<u64>" => "OptNum",
        other if other == struct_name => "Struct",
        // P3-3a: a boundary-struct return maps to Json (dispatch keeps the
        // Value-domain lowering; the structural identity rides the
        // parallel ret_boundary_struct field).
        other if ret_boundary_struct_of_ty(other).is_some() => "Json",
        other => {
            return Err(format!(
                "native sig `{sig}`: cannot derive a ret name for `{other}` \
                 -- spell `ret` explicitly"
            ));
        }
    };
    Ok(mapped.to_string())
}

/// P3-3a: the boundary-struct name a sig return type spells, if any.
/// Mirrors `parse_sig`'s classification (capitalized single path segment,
/// optional `Option<..>` wrap; `Route` stays excluded — matched earlier).
pub(crate) fn ret_boundary_struct_of_ty(ty: &str) -> Option<String> {
    let name = ty
        .strip_prefix("Option<")
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(ty)
        .trim();
    let legal = !name.is_empty()
        && name.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !name.contains("::");
    (legal && name != "Route" && name != "String" && name != "Bool").then(|| name.to_string())
}
/// P3-3a: the boundary-struct name of a full sig (the return part after
/// `->`, Result-unwrapped).
pub(crate) fn ret_boundary_struct_of_sig(sig: &str) -> Option<String> {
    let ret = sig.split("->").nth(1).unwrap_or("").trim();
    let inner = ret
        .strip_prefix("Result<")
        .and_then(|s| {
            s.strip_suffix(", String>")
                .or_else(|| s.strip_suffix(",String>"))
        })
        .map(str::trim)
        .unwrap_or(ret);
    ret_boundary_struct_of_ty(inner)
}

/// P3-3c: the generic name a transport sig spells — the `<P: serde::Serialize,
/// R: serde::DeserializeOwned>` prefix declares it and the return side
/// carries it as `Option<R>`. This is the T-row marker: `Some("R")` flags
/// the row (`ret_transport`) and — critically — OVERRIDES the structural
/// read of the same text (`ret_boundary_struct_of_sig` on `Option<R>`
/// would otherwise claim `R` as a struct name, a phantom the artifact
/// has no such struct for). Mirrors `parse_sig`'s generic classification.
pub(crate) fn sig_transport_generic(sig: &str) -> Option<String> {
    let s = sig.trim_start();
    let rest = s.strip_prefix('<')?;
    let mut depth = 1usize;
    let mut end = None;
    for (i, ch) in rest.char_indices() {
        match ch {
            '<' => depth += 1,
            '>' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let end = end?;
    let prefix = &rest[..end];
    if !rest[end + 1..].trim_start().starts_with('(') {
        // The `<..>` was not a generics prefix (e.g. a stray comparison —
        // the sig grammar never has one, so this is a defense in depth).
        return None;
    }
    let mut names = Vec::new();
    for item in prefix.split(',') {
        let name = item.split(':').next().unwrap_or("").trim();
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return None;
        }
        names.push(name.to_string());
    }
    if names.is_empty() {
        return None;
    }
    let ret = sig.split("->").nth(1)?.trim();
    let inner = ret
        .strip_prefix("Result<")
        .and_then(|s| {
            s.strip_suffix(", String>")
                .or_else(|| s.strip_suffix(",String>"))
        })
        .map(str::trim)
        .unwrap_or(ret);
    let opt = inner
        .strip_prefix("Option<")
        .and_then(|s| s.strip_suffix('>'))?
        .trim();
    names.iter().find(|n| n == &opt).cloned()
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
        self.resolve_with_facts(struct_name, None, None)
    }

    /// `resolve()` with the stage-B typing facts (batch 4b, P9): a lib row
    /// whose toml `sig` is ABSENT derives its signature from the facts —
    /// param names/type from `functions[]` (the fn's own body + call sites),
    /// the boundary carrier per P8 (`Object`/`Vec<⊥>` → `serde_json::Value`).
    /// A row with NO facts and NO sig keeps the historical failure for the
    /// lib-layer caller to report. Facts never override a spelled sig — the
    /// toml keeps winning for as long as its row survives (the retirement is
    /// row-by-row: delete the sig, the facts take over).
    pub fn resolve_with_facts(
        &mut self,
        struct_name: &str,
        facts: Option<&LibFacts>,
        census: Option<&crate::callsite_scan::CallSiteShapes>,
    ) -> Result<(), String> {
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
                // 4b: a sig-less row with typing facts derives its sig from
                // them (the P9 path). The rendered text is the same grammar
                // `parse_sig` consumes, so every downstream splice is
                // unchanged.
                // S3d pilot: `param_structs` is a per-row flip for the
                // FACTS-derived ABI only — a spelled `sig` is the contract
                // (mutually exclusive by construction), and the awaited
                // marshalling path has no struct arm yet (sync rows only).
                if !f.param_structs.is_empty() {
                    if f.sig.is_some() {
                        return Err(format!(
                            "native `{}`: `param_structs` needs a sig-less row \
                             (the facts derive the ABI; a spelled sig is the contract)",
                            f.name
                        ));
                    }
                    if f.r#async == Some(true) || self.awaited.iter().any(|n| n == &f.name) {
                        return Err(format!(
                            "native `{}`: `param_structs` needs a SYNC row \
                             (the awaited marshalling has no struct arm yet)",
                            f.name
                        ));
                    }
                }
                let mut args = f.args.clone();
                // S3d: the resolved struct names per ARG POSITION (empty
                // string = not flipped) — the call-site marshalling and the
                // types.rs appendix read this list by index.
                let mut param_structs: Vec<String> = Vec::new();
                let sig = match (&f.sig, facts) {
                    (Some(s), facts_for_kind) => {
                        // P2-c: a sig row may bare its args — the call-site
                        // marshalling kinds then derive from the SIG's param
                        // ABI crossed with the facts' argument shape
                        // (kinds_from_sig), NOT from the facts alone: the
                        // facts-only mapping sends every value-shaped
                        // argument down the by-reference Value bus while a
                        // `&str` sig demands JSON text. Rows whose spelled
                        // flavor is an &str-wire synonym (JsonProj / Json /
                        // Extra) keep their spelled args — the mechanism is
                        // deliberately silent there.
                        let rust_name = f.rust.clone().unwrap_or_else(|| smart_snake(&f.name));
                        if args.is_empty() {
                            if let Some(fs) = facts_for_kind {
                                let owner = lib_owner_of(g, &f.name);
                                match kinds_from_sig(
                                    s,
                                    &rust_name,
                                    fs,
                                    owner.as_str(),
                                    &f.name,
                                    census,
                                ) {
                                    Ok(kinds) => args = kinds,
                                    Err(why) => eprintln!(
                                        "note: native `{}` keeps empty args (sig x facts derive: {why})",
                                        f.name
                                    ),
                                }
                            }
                        }
                        Some(s.clone())
                    }
                    (None, Some(fs)) => {
                        let owner = lib_owner_of(g, &f.name);
                        match derive_sig(fs, owner.as_str(), &f.name, census, &f.param_structs) {
                            // A no-sig row without derivable facts keeps its
                            // historical shape (primitive layer, spelled
                            // `ret`): the facts are an opportunity, never an
                            // obligation — `debug` has no JS body at all.
                            Ok((s, kinds, structs)) => {
                                // The marshalling kinds belong to the SAME
                                // derivation (an awaited call site reads this
                                // row's args): an explicitly spelled args
                                // list keeps winning — retirement is
                                // row-by-row.
                                if args.is_empty() {
                                    args = kinds;
                                    // S3d: the flipped struct names ride
                                    // only with the derived kinds (a spelled
                                    // args list rejects the flag above).
                                    param_structs = structs;
                                }
                                Some(s)
                            }
                            Err(why) => {
                                eprintln!(
                                    "note: native `{}` keeps its toml row (facts derive: {why})",
                                    f.name
                                );
                                None
                            }
                        }
                    }
                    (None, None) => None,
                };
                let layer = if f.jsrt_path.is_some() {
                    "jsrt"
                } else if sig.is_some() {
                    "lib"
                } else {
                    "primitive"
                };
                let ret = match (&f.ret, &sig) {
                    (Some(r), _) => r.clone(),
                    (None, Some(sig)) => ret_from_sig(sig, struct_name)?,
                    (None, None) => {
                        // Type-zero (batch 4b/6): a row may leave `ret` unstated
                        // when its `@function` declaration supplies it — the
                        // merge (`merged_host_fns`) fills the empty slot and
                        // `TranslateConfig::load` fails closed when nothing
                        // backs it. Defer instead of erroring here.
                        String::new()
                    }
                };
                let is_async = f
                    .r#async
                    .unwrap_or_else(|| sig.as_deref().is_some_and(sig_is_async));
                // P3-3a: a boundary-struct sig spells its struct after the
                // arrow; record it in parallel (ret stays `Json` for the
                // dispatch paths — P3-3b owns the call-site flip).
                // P3-3c: a transport sig spells its return as a prefix
                // generic (`Option<R>`) — `ret_transport` flags the row and
                // the phantom-struct read of the same text is nulled (an
                // `R`-shaped name is a generic, not a struct).
                let ret_transport = sig
                    .as_deref()
                    .is_some_and(|s| sig_transport_generic(s).is_some());
                // A transport row's dispatch stays Value-domain (`Json`)
                // until the flip — any other spelled `ret` contradicts the
                // monomorphized call sites the row implies.
                if ret_transport && !ret.is_empty() && ret != "Json" {
                    return Err(format!(
                        "native `{rust}`: a transport sig (`Option<generic>` ret) \
                         spells ret = `{ret}` - only `Json` is legal while the \
                         dispatch stays Value-domain"
                    ));
                }
                // P3-3c-2: the payload slot must be spelled `GenSer` — the
                // transport arm consumes that position as a typed payload
                // (kinds_from_sig cannot derive an Arg kind for a `&P`
                // param, so bare-args transport rows are config errors).
                if ret_transport {
                    let gen_ser_count = args.iter().filter(|a| a.as_str() == "GenSer").count();
                    if gen_ser_count != 1 {
                        return Err(format!(
                            "native `{rust}`: a transport sig must spell its payload \
                             slot as `GenSer` in `args` (found {gen_ser_count}; the sig's `&P` \
                             param position)"
                        ));
                    }
                }
                let ret_boundary_struct = if ret_transport {
                    None
                } else {
                    sig.as_deref().and_then(ret_boundary_struct_of_sig)
                };
                fns.push(NativeFnEntry {
                    js_name: Some(f.name.clone()),
                    rust_name: rust,
                    source: g.source.clone(),
                    args,
                    ret,
                    r#async: is_async,
                    async_deferred: f.r#async.is_none() && sig.is_none() && f.ret.is_none(),
                    ret_boundary_struct,
                    ret_transport,
                    section: f.section.clone(),
                    doc: f.doc.clone(),
                    params: f.params.clone(),
                    is_host: f.is_host.unwrap_or(true),
                    layer: (layer != "primitive").then(|| layer.to_string()),
                    jsrt_path: f.jsrt_path.clone(),
                    tz_offset_sec: f.tz_offset_sec,
                    sig,
                    absent_sentinels: f.absent_sentinels.clone(),
                    param_structs,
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
    /// `Unit`/...). `Unit` emits a statement block. Type-zero (batch 4e):
    /// may be left empty — `load()` derives it, either from the target host
    /// row (host/jsrt/lib/host_cb_ref/pair_split) or from the kind itself
    /// for the self-contained emitters (`json_stringify` / `object_to_script`
    /// / `object_array_to_script` / `helper` = Str; `json_is_empty_object`
    /// / `case_insensitive_includes` = Bool). Nothing derivable = config
    /// error.
    #[serde(default)]
    pub ret: String,
    /// Optional per-mapping argument kinds (`Str`/`Num`/`Bool`/`OptStr`/
    /// `OptNum`/`OptBool`/`JsonLit`/`JsonProj`/`Json`), overriding the
    /// target host fn's `native_functions` entry. Empty = derive from the
    /// target row (every kind that dispatches to a fn); a row whose
    /// call-site boundary genuinely differs (a JSON literal where the trait
    /// takes `&str`) spells its own list.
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
    // The declaration's Promise-ness decides the await semantics when the
    // row states neither `async` nor a `sig` (type-zero rows drop
    // `async = true`): `load` fails closed on a row that stays deferred.
    if out.async_deferred {
        out.r#async = d.is_async;
        out.async_deferred = false;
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
        async_deferred: false,
        ret_boundary_struct: None,
        ret_transport: false,
        section: None,
        doc: d.doc.clone(),
        params: d.params.clone(),
        is_host: true,
        layer: None,
        jsrt_path: None,
        tz_offset_sec: None,
        sig: None,
        absent_sentinels: std::collections::BTreeMap::new(),
        param_structs: Vec::new(),
    }
}

/// Batch 4e: fill the `ret` of every type-zero call mapping. The source is
/// the KIND itself for the self-contained emitters (they always produce one
/// `JsType`) or the merged target row for everything dispatched to a host /
/// lib / jsrt fn. A mapping that states its own `ret` keeps it; nothing
/// derivable fails closed — never a silent default.
pub fn derive_call_mapping_rets(
    mappings: &mut [CallMappingEntry],
    merged: &[NativeFnEntry],
) -> Result<(), String> {
    for m in mappings {
        if !m.ret.is_empty() {
            continue;
        }
        let derived = match m.kind.as_str() {
            "json_stringify" | "object_to_script" | "object_array_to_script" | "helper" => {
                Some("Str".to_string())
            }
            "json_is_empty_object" | "case_insensitive_includes" => Some("Bool".to_string()),
            _ => merged
                .iter()
                .find(|e| e.rust_name == m.target)
                .map(|e| e.ret.clone())
                .filter(|r| !r.is_empty()),
        };
        m.ret = derived.ok_or_else(|| {
            format!(
                "[host] call_mappings `{}`: no `ret` and no type source \
                 (kind `{}`, target `{}`)",
                m.js, m.kind, m.target
            )
        })?;
    }
    Ok(())
}

/// Batch 4f: fill the `route`/`delay` field types from the generator
/// invariants — the ctor signature takes `route_field_type` and
/// `DelayInline` writes `Some(x as delay_field_type)`, so the struct field
/// must match or the emitted code will not compile. Every other field is
/// declared host-struct ABI (the JS corpus never sees `keep_flags` /
/// `trace_id`) and must spell its type: nothing derivable fails closed.
/// Empty `semantics` also defaults to the field name here.
pub fn resolve_route_fields(rs: &mut RouteStructConfig) -> Result<(), String> {
    let (route_ty, delay_ty) = (rs.route_field_type.clone(), rs.delay_field_type.clone());
    for f in &mut rs.fields {
        if f.semantics.is_empty() {
            f.semantics = f.name.clone();
        }
        if f.r#type.is_empty() {
            f.r#type = match f.semantics.as_str() {
                "route" => route_ty.clone(),
                "delay" => format!("Option<{delay_ty}>"),
                _ => {
                    return Err(format!(
                        "[[route_struct.fields]] `{}`: no `type` and no generator \
                         invariant to derive one",
                        f.name
                    ));
                }
            };
        }
    }
    Ok(())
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
    /// Type-zero (batch 4b/6): the row states nothing — no `args`, no `ret`,
    /// no `async`, no `sig` — so the body-less `@function` declaration is the
    /// type source: it fills `ret` and its Promise-ness decides `async`
    /// (`fill_from_decl` clears the flag). A row that stays deferred after
    /// the merge fails closed in [`TranslateConfig::load`]; a row that
    /// still spells its `ret` keeps the historical semantics (`async` from
    /// the toml field or the sig, default sync).
    #[serde(default)]
    pub async_deferred: bool,
    /// P3-3a: for a `sig` whose return spells a boundary struct
    /// (`Option<S_..>` / `S_..`), the STRUCT NAME. Kept PARALLEL to `ret`
    /// (which records `Json` for dispatch compatibility — the awaited and
    /// by-name call paths keep their Value-domain lowering until P3-3b
    /// flips the call sites typed); only the lib-body translation consumes
    /// this to emit the struct literal return.
    #[serde(default)]
    pub ret_boundary_struct: Option<String>,
    /// P3-3c: a transport sig — `<P: serde::Serialize, R: ...>` with an
    /// `Option<R>` return (see `sig_transport_generic`). The row's call
    /// sites monomorphize `<P, R>` per site (A2); the per-site R evidence
    /// resolves through the typing artifact's `(owner, var)` locals, never
    /// a toml claim. Mutually exclusive with `ret_boundary_struct`.
    #[serde(default)]
    pub ret_transport: bool,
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
    /// S3d pilot: the flipped param struct names, INDEX-ALIGNED to `args`
    /// (empty string = not flipped). Filled only by the facts derivation of
    /// a `param_structs` row (sync, sig-less); the call-site marshalling
    /// deserializes (`from_value::<S_..>().unwrap_or_default()`) and the
    /// types.rs appendix renders the structs (they join the import scan
    /// via `boundary_import_names`). Not a type spelling — the names come
    /// from the typing artifact (D-12), same family as
    /// `ret_boundary_struct`.
    #[serde(default)]
    pub param_structs: Vec<String>,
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
            emission: EmissionConfig::default(),
        }
    }

    /// Load a `js2rust.toml` file. Missing keys fall back to defaults.
    /// Returns an error if the file cannot be read or parsed as TOML.
    ///
    /// The typing facts (`.temp/sv_typing.json` beside the config) join the
    /// resolve when they exist (batch 4b, P9): a lib row without a toml
    /// `sig` derives its signature from them. A missing artifact is not an
    /// error — the config then behaves exactly as before (every lib row
    /// keeps needing its sig until its retirement deletes the line).
    pub fn load(path: impl AsRef<std::path::Path>) -> Result<Self, String> {
        let content = std::fs::read_to_string(path.as_ref())
            .map_err(|e| format!("Failed to read config {}: {}", path.as_ref().display(), e))?;
        let mut cfg: TranslateConfig = toml::from_str(&content)
            .map_err(|e| format!("Failed to parse config {}: {}", path.as_ref().display(), e))?;
        let base_dir = path
            .as_ref()
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| std::path::PathBuf::from("."));
        let facts = LibFacts::load(&base_dir.join(".temp").join("sv_typing.json")).ok();
        // P2-c callsite census: the per-(function, param) argument-form
        // evidence the marshalling-kind derivation consumes (the &str-wire
        // flavor — literal / dynamic / raw-extra — and the omission
        // histogram behind the Opt* falsy-default kinds). Scanned only when
        // some row could use it (a bare args row); otherwise free.
        let census_names: Vec<String> = facts
            .as_ref()
            .map(|_| {
                cfg.host
                    .helper_group
                    .iter()
                    .flat_map(|g| g.functions.iter())
                    .filter(|f| f.args.is_empty())
                    .map(|f| f.name.clone())
                    .collect()
            })
            .unwrap_or_default();
        let census = if census_names.is_empty() {
            None
        } else {
            let root = base_dir.join(&cfg.corpus.root);
            Some(crate::callsite_scan::scan(&root, &census_names))
        };
        // v3 derivations (see crates/docs/archive/PLAN_toml_slimming.md): the parsed form is
        // minimal; these fills make the resolved config identical to what the
        // expanded tables used to spell.
        cfg.corpus.resolve_aliases();
        cfg.host
            .resolve_with_facts(&cfg.route_struct.name, facts.as_ref(), census.as_ref())?;
        // Type-zero fail-closed, post-merge: an unstated `ret`/`async` on a
        // native row or `ret` on a call mapping must be backed by the facts /
        // declaration sources — the merged table is where both are visible
        // (a primitive row's declaration-supplied type, a builtin's row).
        if cfg
            .host
            .native_functions
            .iter()
            .any(|f| f.ret.is_empty() || f.async_deferred)
            || cfg.host.call_mappings.iter().any(|m| m.ret.is_empty())
        {
            let sources = cfg.decl_sources(&base_dir)?;
            let decl_text = sources.join("\n");
            let merged = merged_host_fns(&cfg.host.native_functions, Some(&decl_text));
            if let Some(bad) = merged.iter().find(|f| f.ret.is_empty() || f.async_deferred) {
                return Err(format!(
                    "native `{}`: no @function declaration backs its `{}`",
                    bad.rust_name,
                    if bad.ret.is_empty() { "ret" } else { "async" }
                ));
            }
            // Type-zero call mappings (batch 4e): `ret` derives from the kind
            // (self-contained emitters) or the merged target row; nothing
            // derivable = config error.
            derive_call_mapping_rets(&mut cfg.host.call_mappings, &merged)?;
        }
        for c in &mut cfg.route_constructors.constructors {
            if c.ctor.is_empty() && c.shape != "delay_inline" {
                c.ctor = smart_snake(&c.js_name);
            }
        }
        // Type-zero (batch 4f): `route`/`delay` field types derive from the
        // generator invariants; other fields must spell their host-struct
        // type (fail closed). See `resolve_route_fields`.
        resolve_route_fields(&mut cfg.route_struct)?;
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

        // Project rows only, projected onto the config-agnostic view. A
        // type-zero row (`async_deferred`) draws its whole shape from the
        // declaration — comparing the declaration against itself is noise, so
        // it is not handed in at all.
        let entries: Vec<crate::host_decl::TableRow<'_>> = self
            .host
            .native_functions
            .iter()
            .filter(|e| !e.async_deferred)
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
    /// Per-rule fire counts for this run (TRANSLATION_RULES.md ids, batch
    /// 3 / D-6). Zero-hit ids are re-evaluation candidates, not errors.
    pub rule_hits: std::collections::BTreeMap<String, u64>,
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

#[cfg(test)]
mod call_mapping_ret_tests {
    use super::*;

    fn merged_row(rust: &str, ret: &str) -> NativeFnEntry {
        NativeFnEntry {
            js_name: Some(rust.to_string()),
            rust_name: rust.to_string(),
            source: "test.js".to_string(),
            args: Vec::new(),
            ret: ret.to_string(),
            r#async: false,
            async_deferred: false,
            ret_boundary_struct: None,
            ret_transport: false,
            section: None,
            doc: Vec::new(),
            params: Vec::new(),
            is_host: true,
            layer: None,
            jsrt_path: None,
            tz_offset_sec: None,
            sig: None,
            absent_sentinels: Default::default(),
            param_structs: Vec::new(),
        }
    }

    fn mapping(js: &str, kind: &str, target: &str, ret: &str) -> CallMappingEntry {
        CallMappingEntry {
            js: js.to_string(),
            kind: kind.to_string(),
            target: target.to_string(),
            ret: ret.to_string(),
            args: Vec::new(),
            parts: Vec::new(),
            literal_const: String::new(),
        }
    }

    #[test]
    fn kind_constants_cover_the_self_contained_emitters() {
        let mut ms = vec![
            mapping("escape", "helper", "escape", ""),
            mapping("JSON.stringify", "json_stringify", "", ""),
            mapping("objectToScript", "object_to_script", "", ""),
            mapping("isEmptyObject", "json_is_empty_object", "", ""),
            mapping(
                "caseUnSensitiveInclude",
                "case_insensitive_includes",
                "",
                "",
            ),
        ];
        derive_call_mapping_rets(&mut ms, &[]).expect("kind constants derive");
        assert_eq!(ms[0].ret, "Str");
        assert_eq!(ms[1].ret, "Str");
        assert_eq!(ms[2].ret, "Str");
        assert_eq!(ms[3].ret, "Bool");
        assert_eq!(ms[4].ret, "Bool");
    }

    #[test]
    fn target_row_is_the_type_source_and_a_stated_ret_wins() {
        let merged = vec![
            merged_row("foo_lib", "Json"),
            merged_row("bar_lib", "OptStr"),
        ];
        let mut ms = vec![
            mapping("foo", "lib", "foo_lib", ""),
            mapping("bar", "lib", "bar_lib", "Str"),
        ];
        derive_call_mapping_rets(&mut ms, &merged).expect("target ret derives");
        assert_eq!(ms[0].ret, "Json", "empty ret takes the target row's");
        assert_eq!(ms[1].ret, "Str", "a stated ret is never overridden");
    }

    #[test]
    fn nothing_backing_the_slot_fails_closed() {
        let mut ms = vec![mapping("gone", "host", "no_such_row", "")];
        let err = derive_call_mapping_rets(&mut ms, &[]).expect_err("must fail");
        assert!(err.contains("no `ret` and no type source"), "{err}");
        assert!(err.contains("no_such_row"), "{err}");
    }
}

#[cfg(test)]
mod s3d_param_struct_tests {
    use super::*;

    fn facts_with_fields(params: &[(&str, &str)], fields: &[(&str, &str)]) -> LibFacts {
        let mut e = LibFnFacts {
            ret: "Object".to_string(),
            ..LibFnFacts::default()
        };
        for (n, t) in params {
            e.params.push((n.to_string(), t.to_string()));
        }
        for (n, t) in fields {
            e.fields.push((n.to_string(), t.to_string()));
        }
        let mut lf = LibFacts::default();
        lf.entries
            .insert("js_util_get_operator_from_extra".to_string(), e);
        lf
    }

    #[test]
    fn flagged_param_takes_its_struct_name() {
        let facts = facts_with_fields(
            &[("extra", "Obj(S_js_util_get_operator_from_extra_extra)")],
            &[
                ("extra.task_center_user_pk", "Option<String>"),
                ("extra.agent_pk", "Option<String>"),
                ("extra.acc_name", "Option<String>"),
                ("extra.a_user_name", "Option<String>"),
                ("extra.interface_name", "Option<String>"),
            ],
        );
        let (sig, kinds, structs) = derive_sig(
            &facts,
            "js_util_get_operator_from_extra",
            "getOperatorFromExtra",
            None,
            &["extra".to_string()],
        )
        .unwrap();
        assert!(
            sig.contains("extra: &S_js_util_get_operator_from_extra_extra"),
            "{sig}"
        );
        assert_eq!(kinds, ["StructRef"]);
        assert_eq!(
            structs,
            ["S_js_util_get_operator_from_extra_extra".to_string()]
        );
    }

    #[test]
    fn a_required_field_keeps_the_param_dynamic() {
        let facts = facts_with_fields(
            &[("extra", "Obj(S_js_util_x_extra)")],
            &[("extra.remark", "String"), ("extra.opt", "Option<String>")],
        );
        let (sig, kinds, structs) = derive_sig(
            &facts,
            "js_util_get_operator_from_extra",
            "getOperatorFromExtra",
            None,
            &["extra".to_string()],
        )
        .unwrap();
        assert!(
            sig.contains("extra: &serde_json::Value"),
            "fail-closed keeps the dynamic carrier: {sig}"
        );
        assert_eq!(kinds, ["JsonRef"]);
        assert!(structs.iter().all(|s| s.is_empty()));
    }

    #[test]
    fn unflagged_rows_derive_exactly_as_before() {
        let facts = facts_with_fields(
            &[("extra", "Obj(S_js_util_x_extra)")],
            &[("extra.remark", "Option<String>")],
        );
        let (sig, kinds, structs) = derive_sig(
            &facts,
            "js_util_get_operator_from_extra",
            "getOperatorFromExtra",
            None,
            &[],
        )
        .unwrap();
        // No flag, no flip — the Obj( carrier keeps the P8 default.
        assert!(sig.contains("extra: &serde_json::Value"), "{sig}");
        assert_eq!(kinds, ["JsonRef"]);
        assert!(structs.iter().all(|s| s.is_empty()));
    }
}

#[cfg(test)]
mod route_field_type_tests {
    use super::*;

    fn field(name: &str, ty: &str) -> RouteField {
        RouteField {
            name: name.to_string(),
            r#type: ty.to_string(),
            doc: String::new(),
            semantics: String::new(),
        }
    }

    #[test]
    fn route_and_delay_types_derive_from_the_generator_invariants() {
        let mut rs = RouteStructConfig {
            fields: vec![field("route", ""), field("delay", ""), field("msg", "")],
            ..RouteStructConfig::default()
        };
        rs.fields[2].r#type = "Option<String>".to_string();
        resolve_route_fields(&mut rs).expect("derives");
        assert_eq!(rs.fields[0].r#type, "i8", "route takes route_field_type");
        assert_eq!(
            rs.fields[0].semantics, "route",
            "semantics defaults to name"
        );
        assert_eq!(
            rs.fields[1].r#type, "Option<i32>",
            "delay wraps delay_field_type"
        );
        assert_eq!(
            rs.fields[2].r#type, "Option<String>",
            "a stated type is kept"
        );
    }

    #[test]
    fn any_other_field_without_a_type_fails_closed() {
        let mut rs = RouteStructConfig {
            fields: vec![field("trace_id", "")],
            ..RouteStructConfig::default()
        };
        let err = resolve_route_fields(&mut rs).expect_err("must fail");
        assert!(err.contains("trace_id"), "{err}");
        assert!(err.contains("no generator invariant"), "{err}");
    }
}

#[cfg(test)]
mod p8_mapping_tests {
    use super::*;

    #[test]
    fn element_typed_arrays_ride_the_text_bus() {
        // 4b-7: `Vec<String>`/`Vec<Object>` params are uniform `&str` +
        // JSON-text body across every historical row (redis key lists, eop
        // /template literal payloads, snapshot projection inputs).
        assert_eq!(LibFacts::rust_param_ty("Vec<String>"), Some("&str"));
        assert_eq!(LibFacts::rust_param_ty("Vec<Object>"), Some("&str"));
        // The marshalling default is the JSON-literal text (what a majority
        // of the historical rows spell); a row whose call sites pass a
        // different shape keeps its spelled `args`, which always win.
        assert_eq!(LibFacts::marshalling_kind("Vec<String>"), Some("JsonLit"));
        assert_eq!(LibFacts::marshalling_kind("Vec<Object>"), Some("JsonLit"));
    }

    #[test]
    fn obj_shaped_rets_keep_the_struct_name() {
        // The ANONYMOUS array shape carries no struct identity — dynamic.
        assert_eq!(
            LibFacts::rust_ret_ty("Vec<Object>"),
            Some("serde_json::Value".to_string())
        );
        // S2: an Obj-shaped ret keeps its struct name (the P3-3a
        // ret_boundary_struct channel is the consumer side).
        assert_eq!(
            LibFacts::rust_ret_ty("Option<Obj(S_js_util_x)>"),
            Some("Option<S_js_util_x>".to_string())
        );
        assert_eq!(
            LibFacts::rust_ret_ty("Obj(FacetCoded1)"),
            Some("serde_json::Value".to_string())
        );
        assert_eq!(
            LibFacts::rust_ret_ty("Vec<Obj(S_119_Result)>"),
            Some("Vec<S_119_Result>".to_string())
        );
        // A conflict marker must stay un-derivable — fail closed, never a
        // silent `()` (4b-7: getAgeFromIDCard ret String ⊔ i64).
        assert_eq!(LibFacts::rust_ret_ty("冲突(String ⊔ i64)"), None);
    }

    #[test]
    fn owner_snake_matches_the_typing_tool_keys() {
        // 4b-8: the facts owner keys follow the typing tool's casing, which
        // differs from the rust-name smart_snake on digit+uppercase runs.
        assert_eq!(owner_snake("fillB2XOrder"), "fill_b2x_order");
        assert_eq!(super::smart_snake("fillB2XOrder"), "fill_b2_x_order");
        // Every other shape agrees:
        assert_eq!(owner_snake("AINotify"), "ai_notify");
        assert_eq!(
            owner_snake("make531OrderModification"),
            "make531_order_modification"
        );
        assert_eq!(owner_snake("getAgeFromIDCard"), "get_age_from_id_card");
        assert_eq!(owner_snake("isPickedUp"), "is_picked_up");
        assert_eq!(owner_snake("genVerifyCode"), "gen_verify_code");
        assert_eq!(owner_snake("redis"), "redis");
    }
}

/// P2-c: kinds_from_sig — the sig ABI crossed with the facts shape decides
/// the marshalling kinds of a bare-args sig row.
#[cfg(test)]
mod p2c_sig_kind_tests {
    use super::*;

    fn facts_of(pairs: &[(&str, &str)]) -> LibFacts {
        let mut e = LibFnFacts::default();
        for (n, t) in pairs {
            e.params.push((n.to_string(), t.to_string()));
        }
        let mut lf = LibFacts::default();
        lf.entries.insert("js_x_y".to_string(), e);
        lf
    }

    #[test]
    fn str_wire_scalar_and_json_text() {
        use crate::callsite_scan::ParamShapes;
        let facts = facts_of(&[("name", "String"), ("obj", "Object")]);
        // Literal-only census: the compile-time JsonLit form.
        let lit = ParamShapes {
            literals: 3,
            ..ParamShapes::default()
        };
        let census = crate::callsite_scan::CallSiteShapes::for_test(
            "golang",
            vec![ParamShapes::default(), lit],
            2,
        );
        let kinds = kinds_from_sig(
            "(host: &dyn Host, name: &str, obj: &str) -> Result<serde_json::Value, String>",
            "golang",
            &facts,
            "js_x_y",
            "golang",
            Some(&census),
        )
        .unwrap();
        assert_eq!(kinds, ["Str", "JsonLit"]);
        // A DYNAMIC census errs: the dynamic flavor (JsonProj/Json) rebuilds
        // the value through the emitter's dispatch and the JsonLit arm
        // silently destroys structure on a dynamic chain (route 170) — the
        // row must keep its spelled args.
        let dynv = ParamShapes {
            dynamics: 1,
            ..ParamShapes::default()
        };
        let census2 = crate::callsite_scan::CallSiteShapes::for_test(
            "golang",
            vec![ParamShapes::default(), dynv],
            2,
        );
        assert!(
            kinds_from_sig(
                "(host: &dyn Host, name: &str, obj: &str) -> Result<serde_json::Value, String>",
                "golang",
                &facts,
                "js_x_y",
                "golang",
                Some(&census2)
            )
            .is_err()
        );
        // No census at all errs too (the flavor is a callsite fact).
        assert!(
            kinds_from_sig(
                "(host: &dyn Host, name: &str, obj: &str) -> Result<serde_json::Value, String>",
                "golang",
                &facts,
                "js_x_y",
                "golang",
                None
            )
            .is_err()
        );
        // A literal+extra MIX errs.
        let mixed = ParamShapes {
            literals: 1,
            extras: 1,
            ..ParamShapes::default()
        };
        let census3 = crate::callsite_scan::CallSiteShapes::for_test(
            "golang",
            vec![ParamShapes::default(), mixed],
            2,
        );
        assert!(
            kinds_from_sig(
                "(host: &dyn Host, name: &str, obj: &str) -> Result<serde_json::Value, String>",
                "golang",
                &facts,
                "js_x_y",
                "golang",
                Some(&census3)
            )
            .is_err()
        );
        // A UNIFORM extra census takes the raw-passthrough kind.
        let ext = ParamShapes {
            extras: 4,
            ..ParamShapes::default()
        };
        let census5 = crate::callsite_scan::CallSiteShapes::for_test(
            "resendDelivery",
            vec![ParamShapes::default(), ext],
            2,
        );
        let facts_e = facts_of(&[("code", "String"), ("extra", "Object")]);
        let k_ext = kinds_from_sig(
            "(host: &dyn Host, code: &str, extra: &str) -> Result<bool, String>",
            "resendDelivery",
            &facts_e,
            "js_x_y",
            "resendDelivery",
            Some(&census5),
        )
        .unwrap();
        assert_eq!(k_ext, ["Str", "Extra"]);
        // An element-typed list on the text wire feeds the same decision.
        let facts2 = facts_of(&[("input", "Vec<Object>")]);
        let lit2 = ParamShapes {
            literals: 1,
            ..ParamShapes::default()
        };
        let census4 = crate::callsite_scan::CallSiteShapes::for_test("eop614", vec![lit2], 1);
        let k2 = kinds_from_sig(
            "(host: &dyn Host, input: &str) -> Result<serde_json::Value, String>",
            "eop614",
            &facts2,
            "js_x_y",
            "eop614",
            Some(&census4),
        )
        .unwrap();
        assert_eq!(k2, ["JsonLit"]);
    }

    #[test]
    fn value_wire_is_by_reference_and_owned() {
        let facts = facts_of(&[("params", "Object"), ("obj", "Object"), ("n", "String")]);
        let kinds = kinds_from_sig(
            "(host: &dyn Host, params: &serde_json::Value, mut obj: serde_json::Value, n: &str) -> Result<serde_json::Value, String>",
            "f",
            &facts,
            "js_x_y",
            "f",
            None,
        )
        .unwrap();
        assert_eq!(kinds, ["JsonRef", "JsonOwned", "Str"]);
    }

    #[test]
    fn mismatched_shapes_fail_closed() {
        // An &str wire over an i64 facts shape: not derivable — spell args.
        let facts = facts_of(&[("n", "i64")]);
        assert!(
            kinds_from_sig(
                "(host: &dyn Host, n: &str) -> String",
                "f",
                &facts,
                "js_x_y",
                "f",
                None
            )
            .is_err()
        );
        // An i64 wire over a String facts shape.
        let facts2 = facts_of(&[("s", "String")]);
        assert!(
            kinds_from_sig(
                "(host: &dyn Host, s: i64) -> i64",
                "f",
                &facts2,
                "js_x_y",
                "f",
                None
            )
            .is_err()
        );
        // Arity mismatch.
        let facts3 = facts_of(&[("a", "String"), ("b", "String")]);
        assert!(
            kinds_from_sig(
                "(host: &dyn Host, a: &str) -> String",
                "f",
                &facts3,
                "js_x_y",
                "f",
                None
            )
            .is_err()
        );
    }

    #[test]
    fn optional_sig_keeps_the_opt_kind_regardless_of_facts() {
        // P2-b taught that a facts String does not disprove omission; the
        // sig's Option shell IS the contract.
        let facts = facts_of(&[("field", "String")]);
        let kinds = kinds_from_sig(
            "(host: &dyn Host, field: Option<&str>) -> Result<serde_json::Value, String>",
            "f",
            &facts,
            "js_x_y",
            "f",
            None,
        )
        .unwrap();
        assert_eq!(kinds, ["OptStr"]);
        // And the non-optional sig unwraps a facts Option-i64 (Num).
        let facts2 = facts_of(&[("retry", "Option<i64>")]);
        let k2 = kinds_from_sig(
            "(host: &dyn Host, retry: i64) -> Result<serde_json::Value, String>",
            "f",
            &facts2,
            "js_x_y",
            "f",
            None,
        )
        .unwrap();
        assert_eq!(k2, ["Num"]);
    }
}

/// P3-3c: the transport-sig marker (`sig_transport_generic`) — the T-row
/// grammar `<P: serde::Serialize, R: serde::DeserializeOwned>` with an
/// `Option<R>` return.
#[cfg(test)]
mod p33c_transport_sig_tests {
    use super::*;

    const GOLANG_SIG: &str = "<P: serde::Serialize, R: serde::DeserializeOwned>\
                               (host: &dyn Host, name: &str, data: &P) -> Result<Option<R>, String>";

    #[test]
    fn transport_sig_flags_generic() {
        assert_eq!(sig_transport_generic(GOLANG_SIG).as_deref(), Some("R"));
        // The phantom read: the same text's `Option<R>` WOULD otherwise
        // claim `R` as a boundary struct name — resolve() nulls it when
        // the transport marker fires (the `ret_transport` flag).
        assert_eq!(
            ret_boundary_struct_of_sig(GOLANG_SIG).as_deref(),
            Some("R"),
            "the phantom-struct read must exist for the nullification to matter"
        );
    }

    #[test]
    fn non_transport_sigs_stay_unflagged() {
        // A boundary-struct sig is not transport.
        let s = "(host: &dyn Host, location: &str) -> Result<Option<S_resp>, String>";
        assert_eq!(sig_transport_generic(s), None);
        // No generics prefix, generic-looking ret: not transport.
        assert_eq!(
            sig_transport_generic("(host: &dyn Host) -> Result<Option<R>, String>"),
            None
        );
        // Generic prefix, bare R ret: parse_sig rejects it; so do we.
        assert_eq!(
            sig_transport_generic(
                "<P: serde::Serialize, R: serde::Serialize>(host: &dyn Host, data: &P) -> Result<R, String>"
            ),
            None
        );
        // Generic prefix, Option of a NON-generic type: not transport.
        assert_eq!(
            sig_transport_generic(
                "<P: serde::Serialize>(host: &dyn Host, data: &P) -> Result<Option<T>, String>"
            ),
            None
        );
        // No return arrow / no prefix: None, never a panic.
        assert_eq!(sig_transport_generic("host: &dyn Host"), None);
        assert_eq!(sig_transport_generic(""), None);
    }
}
