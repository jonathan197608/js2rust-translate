//! P3-2: boundary signature derivation — the S/M/T/X rules of
//! `BOUNDARY_STATIC_PLAN.md` as a mechanism, not a hand-written table.
//!
//! Inputs (all already on disk at config/codegen time):
//!   * the typing artifact's `functions[].locals` (`Obj(S_…)` shapes) and
//!     `functions[].fields` (typed access paths) — [`StructEnv`] rebuilds the
//!     per-struct field-type table from them;
//!   * `functions[].params/ret/async` — [`crate::config::LibFacts`] (already
//!     loaded by the config);
//!   * the census key-set fingerprints (P3-1a) — [`census_static_keys`]
//!     classifies a slot's per-site evidence.
//!
//! Output: a typed [`BoundarySignature`] (S: concrete struct, T: generic
//! transport slots the call sites monomorphize, scalars as themselves) or an
//! [`Unstructured`] error — `serde_json::Value` never escapes a boundary. The
//! module is pure derivation: nothing in the pipeline consumes it yet (the
//! row flips of P3-4 do, after the P3-3 emitter lands), which keeps this
//! batch codegen-neutral by construction — it does not touch `config.rs`.
//!
//! The two recorders agree with the artifact grammar exactly; the struct
//! completeness rule mirrors the proof discipline: a boundary struct is
//! complete only when every field of the authoritative registry entry has a
//! typed, fully-classifying shape (`Object` / `⊥` / poly / union fields are
//! un-derivable — the campOn array-leaf defect family, surfaced as X).

use std::collections::BTreeMap;

/// Load the [`StructEnv`] from the typing artifact beside a config
/// (`.temp/sv_typing.json`). The P3-1b infer CLI resolves this path against
/// the config's directory — the corpus DATA dir is NOT it in this repo's
/// layout. `None` = missing/unparsable (an unflipped corpus stays
/// byte-identical).
pub fn load_struct_env(config_dir: &std::path::Path) -> Option<StructEnv> {
    let artifact = config_dir.join(".temp").join("sv_typing.json");
    std::fs::read(&artifact).ok().and_then(|raw| {
        serde_json::from_slice::<serde_json::Value>(&raw)
            .ok()
            .map(|v| StructEnv::from_json(&v))
    })
}

/// The installed map shape: struct name -> field -> type text.
type BoundaryFieldMap = std::collections::HashMap<String, BTreeMap<String, String>>;
/// Process-wide boundary field tables (P3-3b), installed once per process
/// by the pipeline drivers (`install_host_layer`) alongside the host
/// table. The route translator's boundary chains consult it by struct
/// name; an uninstalled process yields `None` and every boundary local
/// falls back fail-closed (the pre-P3-3b Value-domain demotion keeps
/// compiling — flipped rows install it everywhere the corpus builds).
static BOUNDARY_FIELDS: std::sync::OnceLock<std::sync::RwLock<Option<BoundaryFieldMap>>> =
    std::sync::OnceLock::new();

/// Install the COMPLETE struct field tables process-wide (first call wins;
/// later calls are no-ops, so repeated driver entries never thrash). Also
/// installs the locals provenance (P3-3c-2) from the same env.
pub fn install_boundary_fields(env: &StructEnv) {
    let cell = BOUNDARY_FIELDS.get_or_init(|| std::sync::RwLock::new(None));
    let mut guard = cell.write().unwrap();
    if guard.is_some() {
        return;
    }
    *guard = Some(
        env.complete
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    );
    drop(guard);
    install_local_origins(env);
}

/// The complete field table of a boundary struct, or `None` (not
/// installed / struct not complete — the caller fails closed).
pub fn boundary_field_table(struct_name: &str) -> Option<BTreeMap<String, String>> {
    let cell = BOUNDARY_FIELDS.get().or(None)?;
    let guard = cell.read().ok()?;
    guard.as_ref()?.get(struct_name).cloned()
}

/// Process-wide locals provenance (P3-3c-2) — installed beside
/// [`install_boundary_fields`] from the same artifact. `(fn, var)` ->
/// `Obj(S_..)` struct name + the binding's source tag.
type BoundaryLocalMap = std::collections::BTreeMap<(String, String), LocalOrigin>;
static BOUNDARY_LOCAL_ORIGINS: std::sync::OnceLock<std::sync::RwLock<Option<BoundaryLocalMap>>> =
    std::sync::OnceLock::new();

/// Install the locals provenance (first call wins; called from
/// [`install_boundary_fields`] with the env it just consumed).
fn install_local_origins(env: &StructEnv) {
    let cell = BOUNDARY_LOCAL_ORIGINS.get_or_init(|| std::sync::RwLock::new(None));
    let mut guard = cell.write().unwrap();
    if guard.is_some() {
        return;
    }
    *guard = Some(env.local_origins.clone());
    let tys = BOUNDARY_LOCAL_TYS.get_or_init(|| std::sync::RwLock::new(None));
    let mut tguard = tys.write().unwrap();
    if tguard.is_none() {
        *tguard = Some(env.local_tys.clone());
    }
}

/// The NON-Obj artifact locals' full tys, installed beside
/// [`install_boundary_fields`] (P3-3c-2 json-leaf backstop).
type BoundaryLocalTyMap = std::collections::BTreeMap<(String, String), String>;
static BOUNDARY_LOCAL_TYS: std::sync::OnceLock<std::sync::RwLock<Option<BoundaryLocalTyMap>>> =
    std::sync::OnceLock::new();

/// The `(fn, var)` local's full artifact ty (`Option<String>`, `i64`,
/// `Vec<⊥>`…), or `None` (not installed / no local record / an Obj local —
/// the Obj evidence lives in [`boundary_local_origin`]).
pub fn boundary_local_ty(fn_name: &str, var: &str) -> Option<String> {
    let cell = BOUNDARY_LOCAL_TYS.get().or(None)?;
    let guard = cell.read().ok()?;
    guard
        .as_ref()?
        .get(&(fn_name.to_string(), var.to_string()))
        .cloned()
}

/// The `(fn, var)` local's struct name + binding source (`await:golang`,
/// ...), or `None` (not installed / the local is not Obj-typed evidence).
pub fn boundary_local_origin(fn_name: &str, var: &str) -> Option<LocalOrigin> {
    let cell = BOUNDARY_LOCAL_ORIGINS.get().or(None)?;
    let guard = cell.read().ok()?;
    guard
        .as_ref()?
        .get(&(fn_name.to_string(), var.to_string()))
        .cloned()
}

/// Every struct whose local binding source is `await:<js_name>` — the
/// per-site R-name set a transport row flip turns into types.rs roots
/// (`await:golang` -> the golang sites' R structs). Deduped and sorted.
pub fn boundary_awaited_structs(js_name: &str) -> Vec<String> {
    let source = format!("await:{js_name}");
    let Some(cell) = BOUNDARY_LOCAL_ORIGINS.get() else {
        return Vec::new();
    };
    let Ok(guard) = cell.read() else {
        return Vec::new();
    };
    let Some(map) = guard.as_ref() else {
        return Vec::new();
    };
    let mut names: Vec<String> = map
        .values()
        .filter(|o| o.source == source)
        .map(|o| o.struct_name.clone())
        .collect();
    names.sort();
    names.dedup();
    names
}

/// P3-3c-2: the definitions a flipped transport row's call sites
/// synthesize at translation time — per-site P payload structs (field ->
/// Rust type) and the shared empty-R struct for discarded sites (R = {},
/// serde ignores unknown fields). NOT in the artifact's registry: the
/// emitter registers them as it translates, the types.rs appendix renders
/// them at the end of codegen.
#[derive(Default)]
struct TransportDefStore {
    /// P struct name -> (field -> Rust type), first registration wins.
    payloads: BTreeMap<String, BTreeMap<String, String>>,
    /// The shared empty-R struct names (one per transport row js name).
    empties: std::collections::BTreeSet<String>,
    /// Nested struct names a boundary field extractor turbofishes
    /// (`from_value::<S_.._data>` in a ret-constructor). Not S roots and
    /// not per-site payloads, yet the per-module import scan must see them
    /// (S2B: js/pay.rs's nested `S_js_pay_pay_merge_resp_data` hit E0425
    /// before this registry existed). The types.rs appendix defines them
    /// as field shapes of the S closure, so nothing renders from here —
    /// this set only feeds `boundary_import_names`.
    nested_field_structs: std::collections::BTreeSet<String>,
}
static TRANSPORT_DEFS: std::sync::OnceLock<std::sync::RwLock<TransportDefStore>> =
    std::sync::OnceLock::new();

/// Register a per-site P payload struct (first registration wins — the
/// name embeds the site's span, so a re-registration is the same site).
pub fn register_transport_payload(name: &str, fields: BTreeMap<String, String>) {
    let cell = TRANSPORT_DEFS.get_or_init(|| std::sync::RwLock::new(TransportDefStore::default()));
    let mut guard = cell.write().unwrap();
    guard.payloads.entry(name.to_string()).or_insert(fields);
}

/// Whether a per-site P payload struct was registered this process (the
/// scope-literal claim's call site consults this when the artifact has no
/// evidence for the owner at all).
pub fn transport_payload_registered(name: &str) -> bool {
    let Some(cell) = TRANSPORT_DEFS.get() else {
        return false;
    };
    let Ok(guard) = cell.read() else {
        return false;
    };
    guard.payloads.contains_key(name)
}

/// The shared empty-R struct for a transport row's discarded sites, as the
/// row's js name spells it (`golang` -> `S_golang_empty`). Registering is
/// idempotent; the name is what the call sites turbofish and the renderer
/// emits.
pub fn ensure_transport_empty(row_js: &str) -> String {
    let name = format!(
        "S_{}_empty",
        crate::rust_translator::expr::rust_ident(row_js)
    );
    let cell = TRANSPORT_DEFS.get_or_init(|| std::sync::RwLock::new(TransportDefStore::default()));
    let mut guard = cell.write().unwrap();
    guard.empties.insert(name.clone());
    name
}

/// Whether `name` is a registered shared empty-R struct (P3-3c-2). The
/// artifact's field tables never carry these — the transport appendix
/// renders them — so the per-site R completeness gate exempts them.
pub fn is_transport_empty(name: &str) -> bool {
    let Some(cell) = TRANSPORT_DEFS.get() else {
        return false;
    };
    let Ok(guard) = cell.read() else {
        return false;
    };
    guard.empties.contains(name)
}

/// Whether any transport def was registered this process (the types.rs
/// appendix consults this — an unflipped corpus registers nothing and its
/// output stays byte-identical).
pub fn transport_defs_used() -> bool {
    let Some(cell) = TRANSPORT_DEFS.get() else {
        return false;
    };
    let Ok(guard) = cell.read() else {
        return false;
    };
    !guard.payloads.is_empty() || !guard.empties.is_empty()
}

/// Register a nested struct name that a boundary field extractor names in
/// a `serde_json::from_value::<…>` turbofish (registered during emission of
/// the ret-constructor; registering is idempotent).
pub fn register_nested_field_struct(name: &str) {
    let cell = TRANSPORT_DEFS.get_or_init(|| std::sync::RwLock::new(TransportDefStore::default()));
    let mut guard = cell.write().unwrap();
    guard.nested_field_structs.insert(name.to_string());
}

/// The registered nested struct names (sorted; deterministic import lists).
pub fn nested_field_structs_snapshot() -> Vec<String> {
    let Some(cell) = TRANSPORT_DEFS.get() else {
        return Vec::new();
    };
    let Ok(guard) = cell.read() else {
        return Vec::new();
    };
    guard.nested_field_structs.clone().into_iter().collect()
}

/// One registered P payload struct: name -> (field -> Rust type).
pub type TransportPayloadDef = (String, BTreeMap<String, String>);

/// P3-3c-2 (completing writes): the registered field map (key -> RUST ty)
/// of one transport payload/view struct — the write lowering reads the
/// field's spelling and Option shell from it.
pub fn transport_payload_fields(name: &str) -> Option<BTreeMap<String, String>> {
    let cell = TRANSPORT_DEFS.get_or_init(|| std::sync::RwLock::new(TransportDefStore::default()));
    let guard = cell.read().ok()?;
    guard.payloads.get(name).cloned()
}

/// Snapshot of the transport defs for rendering (sorted; deterministic).
pub fn transport_defs_snapshot() -> (Vec<TransportPayloadDef>, Vec<String>) {
    let empty = (Vec::new(), Vec::new());
    let Some(cell) = TRANSPORT_DEFS.get() else {
        return empty;
    };
    let Ok(guard) = cell.read() else {
        return empty;
    };
    (
        guard
            .payloads
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        guard.empties.iter().cloned().collect(),
    )
}

/// The persisted transport-def snapshot — `.temp/transport_defs.json`
/// beside the typing artifact. The registry is PROCESS-global and fills
/// only during translation, yet the types.rs appendix must render in
/// pre-translation processes too (build.rs stage 0 / the codegen CLI's
/// stage 0, where no translation has run yet): the file is the stable
/// medium between one full pipeline run and the next build's early
/// stages, the same role `.temp/sv_typing.json` plays for the S rows.
pub fn transport_defs_snapshot_path(config_dir: &std::path::Path) -> std::path::PathBuf {
    config_dir.join(".temp").join("transport_defs.json")
}

/// One transport-def set: the per-site P payload structs and the shared
/// empty-R names an appendix render (and its persist) carries.
pub type TransportDefSet = (Vec<TransportPayloadDef>, Vec<String>);

/// Read the persisted transport-def snapshot. PURE — the process registry
/// is never touched: a stage-0 render must not leak stale defs into the
/// same process's later full-pipeline registry. The CLI and build.rs are
/// single-process chains (stage 0 → infer → translate → the entry
/// appendix, whose render is registry-authoritative); an early hydrate
/// variant that populated the global registry left a restore-after-flip
/// run rendering the defunct flip's structs — an open feedback loop.
pub fn read_transport_defs_snapshot(path: &std::path::Path) -> Option<TransportDefSet> {
    let raw = std::fs::read(path).ok()?;
    let v = serde_json::from_slice::<serde_json::Value>(&raw).ok()?;
    let mut payloads: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    if let Some(map) = v.get("payloads").and_then(|x| x.as_object()) {
        for (name, fields) in map {
            let mut fm = BTreeMap::new();
            if let Some(entries) = fields.as_object() {
                for (f, ty) in entries {
                    if let Some(t) = ty.as_str() {
                        fm.insert(f.clone(), t.to_string());
                    }
                }
            }
            payloads.insert(name.clone(), fm);
        }
    }
    let mut empties = std::collections::BTreeSet::new();
    if let Some(arr) = v.get("empties").and_then(|x| x.as_array()) {
        for e in arr {
            if let Some(s) = e.as_str() {
                empties.insert(s.to_string());
            }
        }
    }
    Some((
        payloads.into_iter().collect(),
        empties.into_iter().collect(),
    ))
}

/// Persist a rendered transport-def set (payload structs + shared
/// empties; the import-only `nested_field_structs` set never renders, so
/// it does not ride the snapshot). Called from `append_boundary_structs`
/// with exactly the set it rendered — including the EMPTY one, so a full
/// pipeline that registered nothing legitimately wipes a stale snapshot
/// (the restore-after-flip cases). Failure is a warning: the snapshot is
/// a cache, never a build contract.
pub fn persist_transport_defs(path: &std::path::Path, defs: &TransportDefSet) {
    let (payloads, empties) = defs;
    let owned: BTreeMap<String, BTreeMap<String, String>> = payloads.iter().cloned().collect();
    let empty_set: std::collections::BTreeSet<String> = empties.iter().cloned().collect();
    let v = serde_json::json!({
        "payloads": owned,
        "empties": empty_set,
    });
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let Ok(bytes) = serde_json::to_vec_pretty(&v) else {
        return;
    };
    if let Err(e) = std::fs::write(path, bytes) {
        eprintln!("warning: transport defs snapshot not written: {e}");
    }
}

/// The typed field table for boundary structs, rebuilt from the typing
/// artifact. Completeness is against `structs.registry` (the shape
/// authority): complete structs may appear in a boundary signature; anything
/// else is [`Unstructured`] evidence, never guessed.
#[derive(Debug, Default, Clone)]
pub struct StructEnv {
    /// struct name -> (field -> full artifact ty string), COMPLETE structs only.
    complete: BTreeMap<String, BTreeMap<String, String>>,
    /// struct name -> the fields that failed (reason). Incomplete/blocked.
    incomplete: BTreeMap<String, Vec<(String, String)>>,
    /// P3-3c-2: `(fn, var) -> (struct name, locals source)` from
    /// `functions[].locals` — the per-site R-name evidence for transport
    /// rows. The source discriminates the binding origin (`await:golang`,
    /// `await:graphql`, `literal:object`, `expr`, ...): a transport row's
    /// call-site turbofish resolves R through it; every other origin is
    /// context (payload vars, plain builders).
    pub local_origins: BTreeMap<(String, String), LocalOrigin>,
    /// P3-3c-2 (json-leaf backstop): every NON-Obj artifact local's full
    /// ty (`(fn, var)` -> `Option<String>` / `i64` / `f64` / `Vec<⊥>` /
    /// …). The translate side's payload lift consults it to prove an
    /// identifier's artifact record agrees with the field it feeds — a
    /// POSITIVE incompatible kind (an array against a text field) is a
    /// divergence that stays closed instead of being silently
    /// re-extracted into the wrong scalar.
    pub local_tys: BTreeMap<(String, String), String>,
}

/// One `functions[].locals` Obj-typed binding, kept with its source tag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalOrigin {
    /// The struct the local is typed as (`Obj(S_..)` inner name).
    pub struct_name: String,
    /// The artifact source tag (`await:golang` / `literal:object` / ...).
    pub source: String,
    /// The artifact ty wrapped the object in `Option<..>` (a
    /// conditionally-constructed local — `let x = c ? {..} : null`). Payload
    /// claims refuse Option-locals (whole-literal construction only); the
    /// R path ignores the flag (Option<R> is its own answer shape).
    pub optional: bool,
}

/// A field that cannot be typed for a boundary struct.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unstructured {
    /// The offending slot, spelled `fn.param` / `fn.ret` / `Struct.field`.
    pub slot: String,
    /// Why it cannot be structured (`Vec<⊥>` element, poly evidence, ...).
    pub evidence: String,
}

impl Unstructured {
    /// The on-the-wall rule: an un-derivable boundary reports the two legal
    /// repair paths, never a Value escape.
    pub fn error_string(&self) -> String {
        format!(
            "E_UNSTRUCTURED_BOUNDARY: {} cannot be structured ({}) — fix inference \
             (derive the missing shape) or change the corpus (declare/stabilize the shape)",
            self.slot, self.evidence
        )
    }
}

/// One boundary slot's shape classification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shape {
    Scalar(ScalarKind),
    Arr(Box<Shape>),
    Opt(Box<Shape>),
    /// A fully-resolved struct (`S_…`, complete in [`StructEnv`]).
    Struct(String),
    /// `Map<String, T>` — typed values (P3-1c; keys dynamic by contract).
    MapV(Box<Shape>),
    /// The dynamic transport boundary (`Object` families, `Vec<⊥>` params):
    /// legal ONLY as a generic transport slot the call site monomorphizes.
    Dynamic,
    /// Un-derivable (⊥ / poly / union / conflict): must not escape.
    Unstructured,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScalarKind {
    I64,
    F64,
    Str,
    Bool,
    Unit,
}

impl Shape {
    /// Parse an artifact ty string. Recognizes the forms the typing artifact
    /// actually emits; everything else (poly/union/conflict markers, ⊥ alone)
    /// classifies `Unstructured`.
    pub fn parse(ty: &str) -> Shape {
        let t = ty.trim();
        if t == "i64" {
            Shape::Scalar(ScalarKind::I64)
        } else if t == "f64" {
            Shape::Scalar(ScalarKind::F64)
        } else if t == "String" {
            Shape::Scalar(ScalarKind::Str)
        } else if t == "bool" {
            Shape::Scalar(ScalarKind::Bool)
        } else if t == "()" {
            Shape::Scalar(ScalarKind::Unit)
        } else if let Some(inner) = t.strip_prefix("Option<").and_then(|s| s.strip_suffix('>')) {
            let leaf = Shape::parse(inner);
            match leaf {
                Shape::Unstructured => Shape::Unstructured,
                other => Shape::Opt(Box::new(other)),
            }
        } else if let Some(inner) = t.strip_prefix("Vec<").and_then(|s| s.strip_suffix('>')) {
            let leaf = Shape::parse(inner);
            match leaf {
                Shape::Unstructured => Shape::Unstructured,
                other => Shape::Arr(Box::new(other)),
            }
        } else if let Some(inner) = t.strip_prefix("Obj(").and_then(|s| s.strip_suffix(')')) {
            Shape::Struct(inner.to_string())
        } else if let Some(inner) = t
            .strip_prefix("Map<String, ")
            .and_then(|s| s.strip_suffix('>'))
        {
            let leaf = Shape::parse(inner);
            match leaf {
                Shape::Unstructured => Shape::Unstructured,
                other => Shape::MapV(Box::new(other)),
            }
        } else if t == "Object"
            || t == "_vec-bottom"
            || t == "Vec<⊥>"
            || t == "Option<⊥>"
            || t == "Option<Vec<⊥>>"
        {
            // object-without-shape and the bottom element families: the
            // transport boundary (a call site's monomorphization owns the
            // concrete type), legal only in a transport slot.
            Shape::Dynamic
        } else {
            Shape::Unstructured
        }
    }
}

/// A derived signature: generic transport slots, the param list, the return.
/// Rendering is diagnostic text (the legacy `parse_sig` grammar has no
/// generics arm — the P3-3 emitter consumes the STRUCT, not the text).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundarySignature {
    pub rust_name: String,
    /// Generic params in order: `P: serde::Serialize` (payload) on params,
    /// `R: serde::de::DeserializeOwned` on returns.
    pub generics: Vec<String>,
    /// Param (name, rendered ty) pairs after `host: &dyn Host`.
    pub params: Vec<(String, String)>,
    /// The return INSIDE the Result (async facts) or bare (sync facts).
    pub ret: String,
    pub is_async: bool,
}

impl BoundarySignature {
    /// The full signature text (diagnostics; not the parse_sig grammar).
    pub fn to_text(&self) -> String {
        let generics = if self.generics.is_empty() {
            String::new()
        } else {
            format!("<{}>", self.generics.join(", "))
        };
        let params = self
            .params
            .iter()
            .map(|(n, t)| format!(", {n}: {t}"))
            .collect::<String>();
        let tail = if self.is_async {
            format!(" -> Result<{}, String>", self.ret)
        } else {
            format!(" -> {}", self.ret)
        };
        format!(
            "fn {}{}(host: &dyn Host{}){}",
            self.rust_name, generics, params, tail
        )
    }
}

/// A struct FIELD must be fully structural: scalars, struct refs (whose own
/// completeness `render_shape` checks), Option/array/map wrappers of those.
/// A dynamic or un-derivable leaf is X evidence — the campOn array-leaf
/// defect family (`Vec<⊥>` fields).
fn shape_structural(shape: &Shape) -> Result<(), &'static str> {
    match shape {
        Shape::Scalar(_) | Shape::Struct(_) => Ok(()),
        Shape::Opt(inner) => shape_structural(inner),
        Shape::Arr(inner) => {
            shape_structural(inner).map_err(|_| "array element is dynamic/un-derivable")
        }
        Shape::MapV(inner) => {
            shape_structural(inner).map_err(|_| "map value is dynamic/un-derivable")
        }
        Shape::Dynamic => Err("dynamic shape (Object / un-typed element)"),
        Shape::Unstructured => Err("un-derivable evidence"),
    }
}

/// Collect the struct names a shape references (excluding `except` — the
/// self-reference of recursive trees). Used by the completeness demotion
/// and the P3-2b emitter's reference closure.
pub(crate) fn shape_refs(shape: &Shape, out: &mut Vec<String>, except: &str) {
    match shape {
        Shape::Struct(s) => {
            if s != except && !out.contains(s) {
                out.push(s.clone());
            }
        }
        Shape::Opt(inner) | Shape::Arr(inner) | Shape::MapV(inner) => {
            shape_refs(inner, out, except)
        }
        _ => {}
    }
}

/// The element struct named by a bare bracket entry (`x.list[]` typed
/// `Obj(S)` / `Option<Obj(S)>`), if any. Scalar elements return `None`
/// (they need no struct).
fn bare_elem_struct(bare: &Option<String>) -> Option<String> {
    let bare = bare.as_deref()?;
    let core = bare
        .strip_prefix("Option<")
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(bare);
    core.strip_prefix("Obj(")
        .and_then(|s| s.strip_suffix(')'))
        .map(|s| s.to_string())
}

/// The element struct of an already-typed direct entry (`Vec<Obj(E)>` /
/// `Option<Vec<Obj(E)>>`), if the element is a struct.
fn direct_elem_struct(direct: &str) -> Option<String> {
    let core = direct
        .strip_prefix("Option<Vec<")
        .or_else(|| direct.strip_prefix("Vec<"))
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(direct);
    core.strip_prefix("Obj(")
        .and_then(|s| s.strip_suffix(')'))
        .map(|s| s.to_string())
}

/// Record `sub` field typings on an element struct, and accumulate its
/// synthesized registry entry (union of observed (field, ty) pairs, first
/// ty wins — mirrors the depth-1 rule).
fn record_elem_subs(
    field_ty: &mut BTreeMap<(String, String), String>,
    elem_struct: &str,
    subs: &[(String, String)],
    synth_registry: &mut BTreeMap<String, Vec<(String, String)>>,
) {
    let entry = synth_registry.entry(elem_struct.to_string()).or_default();
    for (sub, ty) in subs {
        if field_ty
            .insert((elem_struct.to_string(), sub.clone()), ty.clone())
            .is_none()
            && !entry.iter().any(|(f, _)| f == sub)
        {
            entry.push((sub.clone(), ty.clone()));
        }
    }
}

/// Whether a slot (in the census fingerprint terms) is statically keyed at
/// EVERY observed site. A computed key or a spread makes the site's shape
/// unknowable — X risk for an M/T derivation (an `Object` slot whose every
/// site is static-keyed is structurable per-site; one unknown site is not).
pub fn census_static_keys(slot: &crate::callsite_scan::ParamShapes) -> Result<(), Unstructured> {
    if slot.dyn_key_objs > 0 {
        return Err(Unstructured {
            slot: String::new(),
            evidence: format!(
                "{} call site(s) pass a computed-key or spread object",
                slot.dyn_key_objs
            ),
        });
    }
    Ok(())
}

impl StructEnv {
    /// Load from a `sv_typing.json` artifact (bytes or path string). See the
    /// module doc for the reconstruction algorithm.
    pub fn from_json(v: &serde_json::Value) -> Self {
        let mut local_struct: BTreeMap<(String, String), String> = BTreeMap::new();
        let mut fields: Vec<(String, Vec<String>, String)> = Vec::new();
        // P3-3c-2: locals provenance for the transport-row per-site R lookup.
        let mut local_origins: BTreeMap<(String, String), LocalOrigin> = BTreeMap::new();
        // P3-3c-2 (json-leaf backstop): the scalar/vec locals the payload
        // lift cross-checks its identifiers against.
        let mut local_tys: BTreeMap<(String, String), String> = BTreeMap::new();
        if let Some(fns) = v.get("functions").and_then(|f| f.as_array()) {
            for f in fns {
                let Some(owner) = f.get("fn").and_then(|x| x.as_str()) else {
                    continue;
                };
                // S3d (D-12 mirror): an Obj-shaped PARAMETER names its struct
                // too — the field walker below resolves a path root through
                // `local_struct`, which only the locals[] pass filled,
                // leaving param-rooted evidence (`extra.task_center_user_pk`)
                // with no owner struct (the registry entry minted by the
                // inference stayed fieldless and the completeness gate
                // silently dropped it from every appendix render). Params
                // seed the walker's resolver only — NOT `local_origins`,
                // whose (owner, var) provenance feeds the transport R
                // lookup and must stay a locals-only channel.
                if let Some(params) = f.get("params").and_then(|x| x.as_array()) {
                    for p in params {
                        let (Some(name), Some(ty)) = (
                            p.get("name").and_then(|x| x.as_str()),
                            p.get("ty").and_then(|x| x.as_str()),
                        ) else {
                            continue;
                        };
                        let core = ty
                            .strip_prefix("Option<")
                            .and_then(|s| s.strip_suffix('>'))
                            .unwrap_or(ty);
                        if let Some(s) = core.strip_prefix("Obj(").and_then(|s| s.strip_suffix(')'))
                        {
                            local_struct
                                .insert((owner.to_string(), name.to_string()), s.to_string());
                        }
                    }
                }
                if let Some(locals) = f.get("locals").and_then(|x| x.as_array()) {
                    for l in locals {
                        let (Some(name), Some(ty)) = (
                            l.get("name").and_then(|x| x.as_str()),
                            l.get("ty").and_then(|x| x.as_str()),
                        ) else {
                            continue;
                        };
                        // strip an Option<..> wrapper (`?.`-typed locals)
                        let optional = ty.starts_with("Option<");
                        let core = ty
                            .strip_prefix("Option<")
                            .and_then(|s| s.strip_suffix('>'))
                            .unwrap_or(ty);
                        if let Some(s) = core.strip_prefix("Obj(").and_then(|s| s.strip_suffix(')'))
                        {
                            local_struct
                                .insert((owner.to_string(), name.to_string()), s.to_string());
                            local_origins.insert(
                                (owner.to_string(), name.to_string()),
                                LocalOrigin {
                                    struct_name: s.to_string(),
                                    source: l
                                        .get("source")
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("")
                                        .to_string(),
                                    optional,
                                },
                            );
                        } else if !ty.is_empty() {
                            local_tys.insert((owner.to_string(), name.to_string()), ty.to_string());
                        }
                    }
                }
                if let Some(own_fields) = f.get("fields").and_then(|x| x.as_array()) {
                    for fl in own_fields {
                        let (Some(name), Some(ty)) = (
                            fl.get("name").and_then(|x| x.as_str()),
                            fl.get("ty").and_then(|x| x.as_str()),
                        ) else {
                            continue;
                        };
                        fields.push((
                            owner.to_string(),
                            name.split('.').map(|s| s.to_string()).collect(),
                            ty.to_string(),
                        ));
                    }
                }
            }
        }
        // Authoritative field lists.
        let mut registry: BTreeMap<String, Vec<String>> = BTreeMap::new();
        if let Some(regs) = v
            .get("structs")
            .and_then(|s| s.get("registry"))
            .and_then(|r| r.as_array())
        {
            for r in regs {
                let Some(name) = r.get("name").and_then(|x| x.as_str()) else {
                    continue;
                };
                let list = r
                    .get("fields")
                    .and_then(|x| x.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(|s| s.to_string()))
                            .collect()
                    })
                    .unwrap_or_default();
                registry.insert(name.to_string(), list);
            }
        }

        // Depth-1 typing, then deeper paths as their parents resolve
        // (bounded fixpoint; JS path depth is small).
        let mut field_ty: BTreeMap<(String, String), String> = BTreeMap::new();
        // P3-3c-2 (flip): CONFLICTING evidence for one (struct, field) —
        // the inference's cross-fn struct sharing can merge N distinct wire
        // responses under one struct name (the rider/AI-query family:
        // `S_func_control_mt_rider_verify_resp.data` carries 17 mutually
        // contradictory typings). The first write used to be silently
        // OVERWRITTEN by whichever fn iterated last (the artifact's array
        // order) — order-dependent, unstably typed, and a silent-miscompile
        // risk once a flipped row's walker reads the table. First-write
        // stays, the clash is recorded, and the completeness pass demotes
        // the struct (fail-closed at ITS consumers, never a wrong emit).
        let mut conflicts: BTreeMap<(String, String), (String, String)> = BTreeMap::new();
        // BOTTOM entries are NOT conflicts: `Vec<⊥>` / `Object` are the
        // lattice's "unsolved" placeholders (phone_segment's `Results` is
        // `Vec<⊥>` while 119's eop157 carried the element evidence) — an
        // unsolved slot loses to any solved one without a clash, the same
        // merge rule the element-lift pass applies.
        let is_bottom_ty = |t: &str| {
            matches!(
                t,
                "Vec<⊥>"
                    | "Option<Vec<⊥>>"
                    | "Vec<Object>"
                    | "Option<Vec<Object>>"
                    | "Object"
                    | "Option<Object>"
                    | "⊥"
                    | "Option<⊥>"
            )
        };
        // The element pass re-reads the raw entry list (the fixpoint below
        // consumes `fields` by move).
        let fields_raw: Vec<(String, Vec<String>, String)> = fields.clone();
        let mut pending: Vec<(String, Vec<String>, String)> = fields;
        // `a` is `Option<..>` wrapping exactly `b` (`a` = `Option<b>`)?
        let is_option_of = |a: &str, b: &str| {
            a.strip_prefix("Option<")
                .and_then(|s| s.strip_suffix('>'))
                .is_some_and(|core| core == b)
        };
        let upsert = |field_ty: &mut BTreeMap<(String, String), String>,
                      conflicts: &mut BTreeMap<(String, String), (String, String)>,
                      key: (String, String),
                      ty: String,
                      progressed: &mut bool| {
            match field_ty.get(&key) {
                None => {
                    field_ty.insert(key, ty);
                    *progressed = true;
                }
                Some(prev) if *prev == ty => {}
                Some(prev) if is_bottom_ty(prev) => {
                    // Unsolved so far, solved now — replace, so deeper
                    // paths re-derive through the solved shape.
                    field_ty.insert(key, ty);
                    *progressed = true;
                }
                // A solved slot encountering an unsolved newcomer: keep
                // the solved one, no clash.
                Some(_) if is_bottom_ty(&ty) => {}
                // PSEUDO-conflicts JOIN instead of demoting: `T` vs
                // `Option<T>` is the same wire shape observed null-aware
                // (`Option<T>` is the safe upper bound — a non-null
                // observation is just this fn never seeing the wire null;
                // serde accepts either spelling). `Obj(A)` vs `Obj(B)`
                // (distinct shape families) stays a real clash below.
                Some(prev) if is_option_of(&ty, prev) => {
                    field_ty.insert(key, ty);
                    *progressed = true;
                }
                Some(prev) if is_option_of(prev, &ty) => {
                    field_ty.insert(key, prev.clone());
                    *progressed = true;
                }
                Some(prev) => {
                    conflicts
                        .entry(key)
                        .or_insert_with(|| (prev.clone(), ty.clone()));
                }
            }
        };
        for _ in 0..8 {
            let mut rest = Vec::new();
            let mut progressed = false;
            for (owner, segs, ty) in pending {
                if segs.len() < 2 {
                    continue;
                }
                let Some(s) = local_struct.get(&(owner.clone(), segs[0].clone())).cloned() else {
                    continue;
                };
                if segs.len() == 2 {
                    let key = (s, segs[1].clone());
                    upsert(&mut field_ty, &mut conflicts, key, ty, &mut progressed);
                    continue;
                }
                // Deeper: walk the WHOLE segment chain (`resp.minResult
                // .extraData.appid` hops THREE fields before its leaf).
                // Each hop must already be known and struct-valued
                // (directly, Option-wrapped, or array-of); an unknown hop
                // defers to the next round, a scalar/leaf hop contradicts
                // the deeper path and the entry is dropped (the shallower
                // type and the registry stay authoritative).
                //
                // S2B fix: the pre-fix code upserted at `(struct,
                // segs[2])` unconditionally — a DEPTH-4+ leaf typed its
                // GRANDPARENT field with the leaf's own type (`String` vs
                // `Option<Obj(..)>` → a fabricated conflict that demoted
                // the whole struct chain, payCreate's minResult family).
                let mut cursor = s;
                let mut hop = 1usize;
                let mut deferred = false;
                let mut dropped = false;
                while hop < segs.len() - 1 {
                    let Some(parent) = field_ty.get(&(cursor.clone(), segs[hop].clone())).cloned()
                    else {
                        deferred = true;
                        break;
                    };
                    let core = parent
                        .strip_prefix("Option<")
                        .and_then(|x| x.strip_suffix('>'))
                        .unwrap_or(&parent);
                    let inner = core
                        .strip_prefix("Obj(")
                        .and_then(|x| x.strip_suffix(')'))
                        .map(|s| s.to_string())
                        .or_else(|| {
                            core.strip_prefix("Vec<Obj(")
                                .and_then(|x| x.strip_suffix(")>"))
                                .map(|s| s.to_string())
                        });
                    let Some(inner) = inner else {
                        // The hop is a scalar/leaf object: a deeper path
                        // contradicts it — record nothing.
                        dropped = true;
                        break;
                    };
                    cursor = inner;
                    hop += 1;
                }
                if deferred {
                    rest.push((owner, segs, ty));
                    continue;
                }
                if dropped {
                    continue;
                }
                let key = (cursor, segs[segs.len() - 1].clone());
                upsert(
                    &mut field_ty,
                    &mut conflicts,
                    key,
                    ty.clone(),
                    &mut progressed,
                );
            }
            pending = rest;
            if !progressed {
                break;
            }
        }

        // ---- Element pass (P3-2a': Vec<struct> shapes) ----------------------
        // A `x.list[]` / `x.list[].sub` field path carries the ELEMENT
        // evidence of the array field `x.list` — the element struct is
        // NAMED there (`Option<Obj(S_.._list_elem)>`), or the element is a
        // scalar (`Option<String>`). When the direct entry for that field
        // is bottom-element evidence (`Vec<⊥>` / `Vec<Object>` families),
        // the lift replaces the bottom with the typed element: the field
        // becomes `Vec<Obj(E)>`-shaped instead of X. Depth-1 brackets only
        // (the corpus has 447 of them at depth 1, 13 at depth 2 — those
        // stay untyped and their fields stay X).
        //
        // Grouped per (owner, head local, array field): the bare entry
        // names the element (or spells a scalar element); the `.sub`
        // entries type the element struct's fields. Deeper brackets and
        // cross-owner duplicates collapse into one group.
        #[derive(Default)]
        struct ElemGroup {
            bare: Option<String>,
            subs: Vec<(String, String)>,
        }
        let mut groups: BTreeMap<(String, String, String), ElemGroup> = BTreeMap::new();
        for (owner, segs, ty) in &fields_raw {
            if segs.len() == 2 && segs[1].ends_with("[]") {
                let f = segs[1][..segs[1].len() - 2].to_string();
                groups
                    .entry((owner.clone(), segs[0].clone(), f))
                    .or_default()
                    .bare = Some(ty.clone());
            } else if segs.len() == 3 && segs[1].ends_with("[]") {
                let f = segs[1][..segs[1].len() - 2].to_string();
                groups
                    .entry((owner.clone(), segs[0].clone(), f))
                    .or_default()
                    .subs
                    .push((segs[2].clone(), ty.clone()));
            }
        }
        // Synthesized element structs (no registry entry names them) join
        // the pool with exactly their typed sub fields.
        let mut synth_registry: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
        for ((owner, head, f), g) in &groups {
            let Some(s) = local_struct.get(&(owner.clone(), head.clone())).cloned() else {
                continue;
            };
            let direct = field_ty.get(&(s.clone(), f.clone())).cloned();
            let Some(direct) = direct else {
                // No direct entry at all: the array field is invisible to
                // the struct (its registry row does not list it) — nothing
                // to lift, but the element fields may still type E for
                // OTHER references.
                if let Some(elem_struct) = bare_elem_struct(&g.bare) {
                    record_elem_subs(&mut field_ty, &elem_struct, &g.subs, &mut synth_registry);
                }
                continue;
            };
            let bad = matches!(
                direct.as_str(),
                "Vec<⊥>" | "Option<Vec<⊥>>" | "Vec<Object>" | "Option<Vec<Object>>"
            );
            if !bad {
                // The direct entry is already element-typed (`Vec<Obj(E)>`)
                // — nothing to lift, but the `x.f[].sub` paths still type
                // E's OWN fields; without recording them E stays incomplete
                // and the recursive demotion would void the parent. Extract
                // the element struct from the direct entry's shape.
                if let Some(elem_struct) = direct_elem_struct(&direct) {
                    record_elem_subs(&mut field_ty, &elem_struct, &g.subs, &mut synth_registry);
                } else if let Some(elem_struct) = bare_elem_struct(&g.bare) {
                    record_elem_subs(&mut field_ty, &elem_struct, &g.subs, &mut synth_registry);
                }
                continue;
            }
            match &g.bare {
                Some(bare) => {
                    // The outer wrapper comes from the direct entry (Vec vs
                    // Option<Vec>); the ELEMENT is the bracket entry's ty,
                    // verbatim (its own Option-ness is per-element).
                    let element = bare.clone();
                    let lifted = if direct.starts_with("Option<Vec<") {
                        format!("Option<Vec<{element}>>")
                    } else {
                        format!("Vec<{element}>")
                    };
                    field_ty.insert((s.clone(), f.clone()), lifted);
                }
                None => {
                    // Only `.sub` paths: the element is a struct whose name
                    // we synthesize (the corpus's own `_elem` naming rule).
                    let elem_struct = format!("{s}_{f}_elem");
                    let lifted = if direct.starts_with("Option<Vec<") {
                        format!("Option<Vec<Obj({elem_struct})>>")
                    } else {
                        format!("Vec<Obj({elem_struct})>")
                    };
                    field_ty.insert((s.clone(), f.clone()), lifted);
                    record_elem_subs(&mut field_ty, &elem_struct, &g.subs, &mut synth_registry);
                }
            }
            if let Some(elem_struct) = bare_elem_struct(&g.bare) {
                record_elem_subs(&mut field_ty, &elem_struct, &g.subs, &mut synth_registry);
            }
        }

        let mut env = StructEnv::default();
        for (name, list) in &registry {
            let mut typed = BTreeMap::new();
            let mut bad: Vec<(String, String)> = Vec::new();
            for field in list {
                // P3-3c-2 (flip): contradictory evidence dominates every
                // other verdict — the field's wire shape is genuinely
                // ambiguous and any single typing would be a guess.
                if let Some((a, b)) = conflicts.get(&(name.clone(), field.clone())) {
                    bad.push((
                        field.clone(),
                        format!("conflicting evidence `{a}` vs `{b}` (cross-fn struct sharing)"),
                    ));
                    continue;
                }
                match field_ty.get(&(name.clone(), field.clone())) {
                    Some(t) => {
                        // A typed path is not enough: the field's SHAPE
                        // must be fully structural (the campOn defect
                        // family — `Vec<⊥>` array leaves — carries a typed
                        // path whose elements the lattice never solved:
                        // X evidence, never a Value field).
                        match shape_structural(&Shape::parse(t)) {
                            Ok(()) => {
                                typed.insert(field.clone(), t.clone());
                            }
                            Err(why) => bad.push((field.clone(), format!("`{t}`: {why}"))),
                        }
                    }
                    None => bad.push((field.clone(), "no typed access path".to_string())),
                }
            }
            if bad.is_empty() {
                env.complete.insert(name.clone(), typed);
            } else {
                env.incomplete.insert(name.clone(), bad);
            }
        }
        // The synthesized element structs join the same completeness pool
        // (their field list IS the typed sub set — nothing else names them).
        for (name, subs) in &synth_registry {
            let typed: BTreeMap<String, String> = subs
                .iter()
                .filter_map(|(f, t)| {
                    shape_structural(&Shape::parse(t))
                        .ok()
                        .map(|_| (f.clone(), t.clone()))
                })
                .collect();
            if typed.len() == subs.len() && !subs.is_empty() {
                env.complete.insert(name.clone(), typed);
            } else {
                env.incomplete.insert(
                    name.clone(),
                    subs.iter().map(|(f, t)| (f.clone(), t.clone())).collect(),
                );
            }
        }
        // Recursive demotion: a complete struct must reference only
        // complete structs (a field `Vec<Obj(E)>` where E is incomplete is
        // a partially-dynamic shape — the boundary would silently carry
        // dynamic elements). Self-references are allowed (recursive trees
        // serialize fine while every OWN field is structural).
        loop {
            let mut demoted: Vec<String> = Vec::new();
            for (name, typed) in &env.complete {
                let mut refs = Vec::new();
                for t in typed.values() {
                    shape_refs(&Shape::parse(t), &mut refs, name);
                }
                if refs
                    .iter()
                    .any(|r| !env.complete.contains_key(r) || demoted.iter().any(|d| d == r))
                {
                    demoted.push(name.clone());
                }
            }
            if demoted.is_empty() {
                break;
            }
            for name in &demoted {
                let typed = env.complete.remove(name).expect("checked above");
                let bad = typed
                    .into_iter()
                    .map(|(f, t)| (f, format!("`{t}`: references an incomplete struct")))
                    .collect();
                env.incomplete.insert(name.clone(), bad);
            }
        }
        env.local_origins = local_origins;
        env.local_tys = local_tys;
        env
    }

    /// The complete field table of a struct, or its failure evidence.
    pub fn resolve(
        &self,
        struct_name: &str,
    ) -> Result<&BTreeMap<String, String>, Vec<&(String, String)>> {
        match self.complete.get(struct_name) {
            Some(m) => Ok(m),
            None => Err(self
                .incomplete
                .get(struct_name)
                .map(|v| v.iter().collect())
                .unwrap_or_default()),
        }
    }

    pub fn is_complete(&self, struct_name: &str) -> bool {
        self.complete.contains_key(struct_name)
    }
}

/// A transport slot: which generic letter, and the wrapper around it.
#[derive(Debug, Clone)]
enum SlotTy {
    Concrete(String),
    Transport {
        generic: String,
        wrapper: TransportWrapper,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TransportWrapper {
    /// `Option<..>` around the transport.
    opt: bool,
    /// `Vec<..>` around the transport (an element-generic array).
    vec: bool,
}

impl TransportWrapper {
    fn none() -> Self {
        TransportWrapper {
            opt: false,
            vec: false,
        }
    }

    fn wrap(&self, inner: &str) -> String {
        let s = if self.vec {
            format!("Vec<{inner}>")
        } else {
            inner.to_string()
        };
        if self.opt { format!("Option<{s}>") } else { s }
    }
}

/// Render one shape for a signature slot against a struct env. `ret_ctx`
/// selects the borrowing context (`&str` / `&S` params vs owned returns).
fn render_shape(
    ty: &str,
    slot_name: &str,
    env: &StructEnv,
    ret_ctx: bool,
) -> Result<SlotTy, Unstructured> {
    render_go(&Shape::parse(ty), slot_name, ty, env, ret_ctx)
}

fn render_go(
    shape: &Shape,
    slot: &str,
    root_ty: &str,
    env: &StructEnv,
    ret_ctx: bool,
) -> Result<SlotTy, Unstructured> {
    match shape {
        Shape::Scalar(k) => Ok(SlotTy::Concrete(match (k, ret_ctx) {
            (ScalarKind::I64, _) => "i64".to_string(),
            (ScalarKind::F64, _) => "f64".to_string(),
            (ScalarKind::Bool, _) => "bool".to_string(),
            (ScalarKind::Unit, _) => "()".to_string(),
            (ScalarKind::Str, true) => "String".to_string(),
            (ScalarKind::Str, false) => "&str".to_string(),
        })),
        Shape::Arr(inner) => {
            let elt = render_go(inner, slot, root_ty, env, ret_ctx)?;
            match elt {
                SlotTy::Concrete(c) => Ok(SlotTy::Concrete(if ret_ctx {
                    format!("Vec<{c}>")
                } else {
                    format!("&[{c}]")
                })),
                // an element transport renders as ONE bare generic; the
                // ARRAY supplies the Vec wrapper (an Option element folds
                // into the generic's Serialize/Deserialize, not the wrapper)
                SlotTy::Transport { .. } => Ok(SlotTy::Transport {
                    generic: String::new(),
                    wrapper: TransportWrapper {
                        opt: false,
                        vec: true,
                    },
                }),
            }
        }
        Shape::Opt(inner) => {
            let leaf = render_go(inner, slot, root_ty, env, ret_ctx)?;
            match leaf {
                SlotTy::Concrete(c) => Ok(SlotTy::Concrete(format!("Option<{c}>"))),
                SlotTy::Transport { generic, wrapper } => Ok(SlotTy::Transport {
                    generic,
                    wrapper: TransportWrapper {
                        opt: true,
                        ..wrapper
                    },
                }),
            }
        }
        Shape::Struct(s) => {
            if let Err(bad) = env.resolve(s) {
                let why = if bad.is_empty() {
                    "not in the struct registry".to_string()
                } else {
                    bad.iter()
                        .map(|(f, r)| format!("{f} ({r})"))
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                return Err(Unstructured {
                    slot: slot.to_string(),
                    evidence: format!("struct {s} fields un-derivable: {why}"),
                });
            }
            Ok(SlotTy::Concrete(if ret_ctx {
                s.clone()
            } else {
                format!("&{s}")
            }))
        }
        Shape::MapV(inner) => {
            let leaf = render_go(inner, slot, root_ty, env, ret_ctx)?;
            match leaf {
                SlotTy::Concrete(c) => {
                    Ok(SlotTy::Concrete(format!("serde_json::Map<String, {c}>")))
                }
                // a map over dynamic values is a dictionary the lattice did
                // not type — keys dynamic AND values dynamic escapes twice.
                _ => Err(Unstructured {
                    slot: slot.to_string(),
                    evidence: format!("map with un-typed values (`{root_ty}`)"),
                }),
            }
        }
        Shape::Dynamic => Ok(SlotTy::Transport {
            generic: String::new(),
            wrapper: TransportWrapper::none(),
        }),
        Shape::Unstructured => Err(Unstructured {
            slot: slot.to_string(),
            evidence: format!("evidence `{root_ty}` is not a derivable shape"),
        }),
    }
}

/// Derive the boundary signature of a lib row from its typing facts.
/// Returns the typed signature (S structs / T generic transports / scalars)
/// or the first un-derivable slot as an [`Unstructured`] error — never a
/// Value escape.
pub fn derive_boundary_sig(
    rust_name: &str,
    js_name: &str,
    facts: &crate::config::LibFnFacts,
    env: &StructEnv,
) -> Result<BoundarySignature, Unstructured> {
    let mut generics: Vec<String> = Vec::new();
    let mut n_payload = 0usize;
    let mut n_read = 0usize;
    let mut params: Vec<(String, String)> = Vec::new();
    for (name, ty) in &facts.params {
        let slot = render_shape(ty, &format!("{js_name}.param {name}"), env, false)?;
        let rendered = match slot {
            SlotTy::Concrete(c) => c,
            SlotTy::Transport {
                generic: _,
                wrapper,
            } => {
                n_payload += 1;
                generics.push(format!("P{n_payload}: serde::Serialize"));
                if wrapper.vec || wrapper.opt {
                    wrapper.wrap(&format!("&P{n_payload}"))
                } else {
                    format!("&P{n_payload}")
                }
            }
        };
        params.push((name.clone(), rendered));
    }
    let ret = match render_shape(&facts.ret, &format!("{js_name}.ret"), env, true)? {
        SlotTy::Concrete(c) => c,
        SlotTy::Transport {
            generic: _,
            wrapper,
        } => {
            n_read += 1;
            generics.push(format!("R{n_read}: serde::de::DeserializeOwned"));
            wrapper.wrap(&format!("R{n_read}"))
        }
    };
    Ok(BoundarySignature {
        rust_name: rust_name.to_string(),
        generics,
        params,
        ret,
        is_async: facts.is_async,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::LibFnFacts;

    /// P3-3c-2 (flip): one struct name shared by two functions whose field
    /// evidence DISAGREES — the inference's cross-fn sharing can merge
    /// distinct wire responses under one name (the rider/AI-query family:
    /// `.data` carried 17 contradictory typings). The struct must demote to
    /// incomplete citing both witnesses, never adopt either silently;
    /// consistent evidence (before or after the flip of the array order)
    /// still completes.
    #[test]
    fn conflicting_field_evidence_demotes_the_struct() {
        let mk = |a_first: bool| {
            let mut fns = vec![
                serde_json::json!({
                    "fn": "js_a_main",
                    "locals": [{"name": "resp", "source": "await:golang", "ty": "Obj(S_shared)"}],
                    "fields": [
                        {"name": "resp.data", "ty": if a_first { "Option<Obj(S_shared_data)>" } else { "Option<String>" }},
                        {"name": "resp.data.code", "ty": "Option<String>"}
                    ],
                    "params": [], "ret": "Object", "async": true
                }),
                serde_json::json!({
                    "fn": "js_b_main",
                    "locals": [{"name": "resp", "source": "await:golang", "ty": "Obj(S_shared)"}],
                    "fields": [
                        {"name": "resp.data", "ty": if a_first { "Option<String>" } else { "Option<Obj(S_shared_data)>" }}
                    ],
                    "params": [], "ret": "Object", "async": true
                }),
            ];
            if !a_first {
                fns.reverse();
            }
            serde_json::json!({
                "structs": { "registry": [
                    {"name": "S_shared", "fields": ["data"]},
                    {"name": "S_shared_data", "fields": ["code"]}
                ]},
                "functions": fns
            })
        };
        for order in [true, false] {
            let env = StructEnv::from_json(&mk(order));
            assert!(
                !env.is_complete("S_shared"),
                "order {order}: contradictory evidence must demote, not adopt"
            );
            let bad = env.resolve("S_shared").unwrap_err();
            assert!(
                bad.iter()
                    .any(|(f, r)| f == "data" && r.contains("conflicting evidence")),
                "order {order}: the reason must cite the clash: {bad:?}"
            );
        }
        // Consistent evidence across fns still completes.
        let same = serde_json::json!({
            "structs": { "registry": [{"name": "S_shared", "fields": ["data"]}]},
            "functions": [
                {
                    "fn": "js_a_main",
                    "locals": [{"name": "resp", "source": "await:golang", "ty": "Obj(S_shared)"}],
                    "fields": [{"name": "resp.data", "ty": "Option<String>"}],
                    "params": [], "ret": "Object", "async": true
                },
                {
                    "fn": "js_b_main",
                    "locals": [{"name": "resp", "source": "await:golang", "ty": "Obj(S_shared)"}],
                    "fields": [{"name": "resp.data", "ty": "Option<String>"}],
                    "params": [], "ret": "Object", "async": true
                }
            ]
        });
        let env = StructEnv::from_json(&same);
        assert!(env.is_complete("S_shared"));
    }

    fn facts_of(params: &[(&str, &str)], ret: &str, is_async: bool) -> LibFnFacts {
        LibFnFacts {
            params: params
                .iter()
                .map(|(n, t)| (n.to_string(), t.to_string()))
                .collect(),
            ret: ret.to_string(),
            is_async,
            fields: Vec::new(),
        }
    }

    fn artifact() -> serde_json::Value {
        serde_json::json!({
            "structs": { "registry": [
                {"name": "S_point", "fields": ["x", "y"]},
                {"name": "S_resp", "fields": ["city", "detail"]},
                {"name": "S_hole", "fields": ["code", "items"]}
            ]},
            "functions": [
                {
                    "fn": "js_util_get_point",
                    "locals": [
                        {"name": "p", "source": "literal", "ty": "Obj(S_point)"},
                        {"name": "ret", "source": "", "ty": "Option<Obj(S_resp)>"},
                        {"name": "h", "source": "expr", "ty": "Obj(S_hole)"}
                    ],
                    "fields": [
                        {"name": "p.x", "ty": "i64"},
                        {"name": "p.y", "ty": "i64"},
                        {"name": "ret.city", "ty": "Option<String>"},
                        {"name": "ret.detail", "ty": "Option<String>"},
                        {"name": "h.code", "ty": "String"},
                        {"name": "h.items", "ty": "Vec<⊥>"}
                    ],
                    "params": [], "ret": "Object", "async": false
                }
            ]
        })
    }

    #[test]
    fn env_resolves_complete_and_flags_incomplete() {
        let env = StructEnv::from_json(&artifact());
        assert!(env.is_complete("S_point"));
        assert!(env.is_complete("S_resp"));
        assert!(!env.is_complete("S_hole"));
        let bad = env.resolve("S_hole").unwrap_err();
        assert_eq!(bad.len(), 1);
        assert_eq!(bad[0].0, "items");
    }

    #[test]
    fn s_row_derives_struct_typed_signature() {
        let env = StructEnv::from_json(&artifact());
        // getAddressByGPS shape: param scalar, ret Option<S_resp>, sync.
        let f = facts_of(&[("location", "String")], "Option<Obj(S_resp)>", true);
        let sig = derive_boundary_sig("get_address_by_gps", "getAddressByGPS", &f, &env).unwrap();
        assert_eq!(sig.generics.len(), 0);
        assert_eq!(
            sig.params,
            vec![("location".to_string(), "&str".to_string())]
        );
        assert_eq!(sig.ret, "Option<S_resp>");
        assert_eq!(
            sig.to_text(),
            "fn get_address_by_gps(host: &dyn Host, location: &str) -> Result<Option<S_resp>, String>"
        );
    }

    #[test]
    fn t_row_derives_generic_transport_signature() {
        let env = StructEnv::from_json(&artifact());
        // golang shape: (name: String, data: Object) -> Option<Object>, async.
        let f = facts_of(
            &[("name", "String"), ("data", "Object")],
            "Option<Object>",
            true,
        );
        let sig = derive_boundary_sig("golang", "golang", &f, &env).unwrap();
        assert_eq!(
            sig.generics,
            vec![
                "P1: serde::Serialize".to_string(),
                "R1: serde::de::DeserializeOwned".to_string()
            ]
        );
        assert_eq!(
            sig.params,
            vec![
                ("name".to_string(), "&str".to_string()),
                ("data".to_string(), "&P1".to_string())
            ]
        );
        assert_eq!(sig.ret, "Option<R1>");
        assert_eq!(
            sig.to_text(),
            "fn golang<P1: serde::Serialize, R1: serde::de::DeserializeOwned>\
             (host: &dyn Host, name: &str, data: &P1) -> Result<Option<R1>, String>"
        );
    }

    #[test]
    fn element_array_ret_carries_the_vec_wrapper() {
        let env = StructEnv::from_json(&artifact());
        // queryPhoneSerialNumber shape: ret Option<Vec<Object>>.
        let f = facts_of(
            &[("phoneNumbers", "Vec<String>")],
            "Option<Vec<Object>>",
            true,
        );
        let sig = derive_boundary_sig("q", "queryPhoneSerialNumber", &f, &env).unwrap();
        assert_eq!(sig.ret, "Option<Vec<R1>>");
    }

    #[test]
    fn incomplete_struct_param_is_x_not_value() {
        let env = StructEnv::from_json(&artifact());
        let f = facts_of(&[("h", "Obj(S_hole)")], "bool", true);
        let err = derive_boundary_sig("takes_hole", "takesHole", &f, &env).unwrap_err();
        assert!(err.evidence.contains("S_hole"), "{}", err.evidence);
        assert!(
            err.error_string()
                .starts_with("E_UNSTRUCTURED_BOUNDARY: takesHole.param h")
        );
    }

    #[test]
    fn poly_evidence_is_x() {
        let env = StructEnv::from_json(&artifact());
        let f = facts_of(&[], "多态{String | i64}", false);
        let err = derive_boundary_sig("poly", "poly", &f, &env).unwrap_err();
        assert!(err.error_string().contains("E_UNSTRUCTURED_BOUNDARY"));
    }

    #[test]
    fn map_with_typed_values_derives_concrete_map() {
        let env = StructEnv::from_json(&artifact());
        let f = facts_of(&[], "Map<String, Obj(S_point)>", false);
        let sig = derive_boundary_sig("m", "m", &f, &env).unwrap();
        assert_eq!(sig.ret, "serde_json::Map<String, S_point>");
    }

    #[test]
    fn map_with_dynamic_values_is_x() {
        let env = StructEnv::from_json(&artifact());
        let f = facts_of(&[], "Map<String, Object>", false);
        let err = derive_boundary_sig("m", "m", &f, &env).unwrap_err();
        assert!(err.evidence.contains("un-typed values"));
    }

    /// P3-2a': `x.list[]` element evidence lifts a `Vec<⊥>` field to a
    /// Vec<struct> shape. The outer wrapper comes from the direct entry;
    /// the element is the bracket entry verbatim.
    fn artifact_with_arrays() -> serde_json::Value {
        serde_json::json!({
            "structs": { "registry": [
                {"name": "S_box", "fields": ["named", "scalar", "hole", "plain"]},
                {"name": "S_box2", "fields": ["named", "scalar", "plain"]},
                {"name": "S_item", "fields": ["code", "label"]}
            ]},
            "functions": [
                {
                    "fn": "js_x_main",
                    "locals": [
                        {"name": "box", "source": "literal", "ty": "Obj(S_box)"},
                        {"name": "box2", "source": "literal", "ty": "Obj(S_box2)"}
                    ],
                    "fields": [
                        {"name": "box.named", "ty": "Vec<⊥>"},
                        {"name": "box.scalar", "ty": "Option<Vec<⊥>>"},
                        {"name": "box.hole", "ty": "Vec<⊥>"},
                        {"name": "box.plain", "ty": "String"},
                        {"name": "box.named[]", "ty": "Option<Obj(S_item)>"},
                        {"name": "box.named[].code", "ty": "String"},
                        {"name": "box.named[].label", "ty": "Option<String>"},
                        {"name": "box.scalar[]", "ty": "Option<String>"},
                        {"name": "box2.named", "ty": "Vec<⊥>"},
                        {"name": "box2.scalar", "ty": "Option<Vec<⊥>>"},
                        {"name": "box2.plain", "ty": "String"},
                        {"name": "box2.named[]", "ty": "Option<Obj(S_item)>"},
                        {"name": "box2.named[].code", "ty": "String"},
                        {"name": "box2.named[].label", "ty": "Option<String>"},
                        {"name": "box2.scalar[]", "ty": "Option<String>"}
                    ],
                    "params": [], "ret": "Object", "async": false
                }
            ]
        })
    }

    #[test]
    fn element_evidence_lifts_vec_bottom_to_vec_struct() {
        let env = StructEnv::from_json(&artifact_with_arrays());
        // S_box2 lifts cleanly: named via the NAMED element struct, scalar
        // via a SCALAR element (its own Option-ness is per-element).
        let boxed = env.resolve("S_box2").expect("S_box2 complete");
        assert_eq!(
            boxed.get("named").map(String::as_str),
            Some("Vec<Option<Obj(S_item)>>")
        );
        assert_eq!(
            boxed.get("scalar").map(String::as_str),
            Some("Option<Vec<Option<String>>>")
        );
        assert_eq!(boxed.get("plain").map(String::as_str), Some("String"));
        // S_box keeps `hole` (no element evidence) — Vec<⊥> stays X, and
        // the element struct itself is complete.
        assert!(!env.is_complete("S_box"), "hole keeps S_box X");
        let bad = env.resolve("S_box").unwrap_err();
        assert!(bad.iter().any(|(f, _)| f == "hole"));
        assert!(env.is_complete("S_item"));
    }

    #[test]
    fn lifted_vec_struct_signature_derives() {
        // A struct whose only fields lift cleanly derives a Vec<struct>
        // ret signature — no X, no Value.
        let v = serde_json::json!({
            "structs": { "registry": [
                {"name": "S_out", "fields": ["rows"]},
                {"name": "S_row", "fields": ["code"]}
            ]},
            "functions": [
                {
                    "fn": "js_y_main",
                    "locals": [{"name": "out", "source": "", "ty": "Obj(S_out)"}],
                    "fields": [
                        {"name": "out.rows", "ty": "Vec<⊥>"},
                        {"name": "out.rows[]", "ty": "Obj(S_row)"},
                        {"name": "out.rows[].code", "ty": "String"}
                    ],
                    "params": [], "ret": "Object", "async": false
                }
            ]
        });
        let env = StructEnv::from_json(&v);
        let f = facts_of(&[], "Obj(S_out)", false);
        let sig = derive_boundary_sig("q", "q", &f, &env).unwrap();
        assert_eq!(sig.ret, "S_out");
        assert!(!sig.to_text().contains("serde_json::Value"));
    }

    #[test]
    fn incomplete_element_struct_demotes_parent() {
        // A lifted Vec<Obj(E)> where E itself has an untyped field: the
        // recursive demotion makes the PARENT incomplete (a boundary over
        // a half-typed element would carry dynamic elements silently).
        let v = serde_json::json!({
            "structs": { "registry": [
                {"name": "S_out", "fields": ["rows"]},
                {"name": "S_bad_row", "fields": ["code", "ghost"]}
            ]},
            "functions": [
                {
                    "fn": "js_z_main",
                    "locals": [{"name": "out", "source": "", "ty": "Obj(S_out)"}],
                    "fields": [
                        {"name": "out.rows", "ty": "Vec<⊥>"},
                        {"name": "out.rows[]", "ty": "Obj(S_bad_row)"},
                        {"name": "out.rows[].code", "ty": "String"}
                    ],
                    "params": [], "ret": "Object", "async": false
                }
            ]
        });
        let env = StructEnv::from_json(&v);
        assert!(!env.is_complete("S_bad_row"));
        assert!(!env.is_complete("S_out"));
        let f = facts_of(&[], "Obj(S_out)", false);
        let err = derive_boundary_sig("q", "q", &f, &env).unwrap_err();
        assert!(err.error_string().contains("S_out"));
    }

    /// Real-corpus run of the S-row judgment (BOUNDARY_STATIC_PLAN section
    /// B): of the nine planned S structs, seven resolve and two carry
    /// `Vec<⊥>` array leaves — getDeliveryResult (cancelList/deliveredList/
    /// rejectedList) and makeMultiStepOrderModification (input). The
    /// mechanized judgment CONTRADICTS the hand table's "all 9 = S": those
    /// two rows are X until the inference side types the array elements.
    #[test]
    #[ignore = "corpus-recon: run with cargo test -p js2rust -- --ignored"]
    fn real_corpus_s_rows_seven_of_nine() {
        // The typing artifact exists only inside the vendoring host repo;
        // this public tree carries no corpus. Point the env var at the
        // host artifact when running the corpus-recon suite with --ignored.
        let path = std::path::PathBuf::from(
            std::env::var("JS2RUST_TYPING_ARTIFACT")
                .expect("JS2RUST_TYPING_ARTIFACT must point at the sv_typing.json artifact"),
        );
        let raw = std::fs::read(&path).expect("typing artifact exists");
        let v: serde_json::Value = serde_json::from_slice(&raw).expect("artifact parses");
        let env = StructEnv::from_json(&v);
        // (rust name, js name, artifact owner) — the artifact's own
        // params/ret/async are the truth; the table only picks the rows.
        let s_rows: &[(&str, &str, &str)] = &[
            (
                "get_delivery_result",
                "getDeliveryResult",
                "js_logistics_get_delivery_result",
            ),
            (
                "get_address_by_gps",
                "getAddressByGPS",
                "js_util_get_address_by_gps",
            ),
            (
                "query_zd_order",
                "queryZDOrder",
                "js_order_data_query_zd_order",
            ),
            (
                "make_multi_step_order_modification",
                "makeMultiStepOrderModification",
                "js_order_data_make_multi_step_order_modification",
            ),
            (
                "wxts_qry_order_state",
                "WXTSQryOrderState",
                "js_pay_wxts_qry_order_state",
            ),
            ("wxts_apply_user", "WXTSApplyUser", "js_pay_wxts_apply_user"),
            ("pay_create", "payCreate", "js_pay_pay_create"),
            ("pay_merge", "payMerge", "js_pay_pay_merge"),
            ("pay_pay", "payPay", "js_pay_pay_pay"),
        ];
        let f = crate::config::LibFacts::load(&path).unwrap();
        let mut ok = 0;
        let mut x = Vec::new();
        for (rust, js, owner) in s_rows {
            let facts = f.entries.get(*owner).expect("owner in facts");
            match derive_boundary_sig(rust, js, facts, &env) {
                Ok(sig) => {
                    ok += 1;
                    // Sanity: every rendered param/ret type is Value-free.
                    let text = sig.to_text();
                    assert!(!text.contains("serde_json::Value"), "Value escaped: {text}");
                }
                Err(e) => x.push(format!("{} -> {}", js, e.error_string())),
            }
        }
        assert_eq!(
            ok, 7,
            "expected 7 derivable S rows, got {ok}; errors: {x:?}"
        );
        assert_eq!(x.len(), 2, "expected exactly 2 un-derivable rows: {x:?}");
        assert!(
            x.iter().any(|s| s.contains("getDeliveryResult")),
            "the array-leaf rows are the X ones: {x:?}"
        );
        assert!(
            x.iter()
                .any(|s| s.contains("makeMultiStepOrderModification")),
            "the array-leaf rows are the X ones: {x:?}"
        );
        // P3-2a' lift check: the element pass narrows getDeliveryResult's
        // ret-struct damage from three Vec<bottom> fields to ONE —
        // rejectedList lifted to the cross-file element struct, deliveredList
        // to a scalar element; only cancelList has no element evidence.
        // The row stays X on cancelList alone.
        let bad = env
            .resolve("S_js_logistics_get_delivery_result_result")
            .unwrap_err();
        assert_eq!(
            bad.len(),
            1,
            "rejectedList/deliveredList must lift; bad: {bad:?}"
        );
        assert_eq!(bad[0].0, "cancelList");
    }

    /// P3-3c-2: the locals provenance (per-site R evidence) — the synthetic
    /// fixture must capture every Obj-typed local with its source tag, and
    /// the await: filter must pick exactly the transport consumers.
    #[test]
    fn local_origins_capture_source_and_await_filter() {
        let v = serde_json::json!({
            "structs": { "registry": [
                {"name": "S_alpha_resp", "fields": ["code"]},
                {"name": "S_payload", "fields": ["acc"]}
            ]},
            "functions": [
                {
                    "fn": "routes_7_route",
                    "locals": [
                        {"name": "resp", "source": "await:golang", "ty": "Option<Obj(S_alpha_resp)>"},
                        {"name": "req", "source": "literal:object", "ty": "Obj(S_payload)"},
                        {"name": "n", "source": "literal:scalar", "ty": "Option<String>"}
                    ],
                    "fields": [
                        {"name": "resp.code", "ty": "Option<String>"},
                        {"name": "req.acc", "ty": "String"}
                    ],
                    "params": [], "ret": "Object", "async": true
                }
            ]
        });
        let env = StructEnv::from_json(&v);
        let got = env
            .local_origins
            .get(&("routes_7_route".to_string(), "resp".to_string()))
            .expect("await local captured");
        assert_eq!(got.struct_name, "S_alpha_resp");
        assert_eq!(got.source, "await:golang");
        let payload = env
            .local_origins
            .get(&("routes_7_route".to_string(), "req".to_string()))
            .expect("payload local captured");
        assert_eq!(payload.source, "literal:object");
        // A scalar local is not struct evidence — never captured.
        assert!(
            !env.local_origins
                .contains_key(&("routes_7_route".to_string(), "n".to_string()))
        );
    }

    /// S3a (the F-1 fix): the persist/read round trip — a pre-translation
    /// stage must reproduce the exact def set the full pipeline rendered,
    /// and the read must be PURE (the registry is never touched, so the
    /// same process's later registry stays authoritative — the early
    /// hydrate variant leaked the stale flip into the restore run).
    #[test]
    fn transport_def_snapshot_round_trip() {
        use std::collections::BTreeMap;
        let path = std::env::temp_dir().join(format!(
            "js2rust_transport_defs_test_{}.json",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        let fields: BTreeMap<String, String> = [("a".to_string(), "Option<String>".to_string())]
            .into_iter()
            .collect();
        let defs: TransportDefSet = (
            vec![("S_site_x_payload".to_string(), fields)],
            vec!["S_golang_empty".to_string()],
        );
        persist_transport_defs(&path, &defs);
        // Purity guard: the read must leave the process registry exactly
        // as it was (other tests may have their own registrations live).
        let registry_before = transport_defs_snapshot();
        let (payloads, empties) = read_transport_defs_snapshot(&path).expect("snapshot reads back");
        assert_eq!(empties, vec!["S_golang_empty".to_string()]);
        let (name, back) = payloads
            .iter()
            .find(|(n, _)| n == "S_site_x_payload")
            .expect("payload survived");
        assert_eq!(name, "S_site_x_payload");
        assert_eq!(
            back.get("a").map(String::as_str),
            Some("Option<String>"),
            "field type round-trips: {back:?}"
        );
        assert_eq!(
            transport_defs_snapshot(),
            registry_before,
            "the read must stay PURE — a registry leak would reappear as a live def"
        );
        // A missing file reads None (fresh checkout); the empty set
        // persists as a two-empty-grid JSON (the post-unflip wipe).
        let _ = std::fs::remove_file(&path);
        assert!(read_transport_defs_snapshot(&path).is_none());
        persist_transport_defs(&path, &(Vec::new(), Vec::new()));
        assert_eq!(
            read_transport_defs_snapshot(&path),
            Some((Vec::new(), Vec::new()))
        );
        let _ = std::fs::remove_file(&path);
    }
}
