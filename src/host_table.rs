//! host_table.rs — native-function *mechanism*: types, emitters, queries.
//!
//! The table it models is `[[host.native_functions]]`: every fn the generated
//! code may call natively, whether a `Host` trait method (`layer =
//! "primitive"`), a bridge builtin (`"jsrt"`) or project `corpus_lib` code
//! (`"lib"`). Only the trait-facing subset is "host" in the narrow sense.
//!
//! The corpus-specific data lives in the project config (`[host]` in
//! js2rust.toml): `native_functions`, `awaited_calls`, `extra_is_host`,
//! `call_mappings`.
//! The route struct's type name (`[route_struct] name`) rides along too: the
//! Host trait's `Struct` returns render it. This module owns everything the
//! translator and the code generator do with that data:
//!
//! 1. [`gen_host_trait`] — the Host trait definition (→ gen.rs)
//! 3. [`is_host_fn`] — callee resolution
//! 4. [`awaited_host_call`] — Rust translator await-position host dispatch
//!
//! The pipeline or the macro expansion installs one [`NativeKb`] per process
//! ([`install_from_config`]) before the first translation query; a process
//! without an installed table answers every query with "unknown".

use crate::config::HostConfig;

// ============================================================================
// Type definitions
// ============================================================================

/// Argument type — maps to both the Host trait parameter type and ArgMarshal.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Arg {
    Str,      // &str / ArgMarshal::Str
    Num,      // i64  / ArgMarshal::Num
    Float,    // f64  / ArgMarshal::Float
    Bool,     // bool / ArgMarshal::Bool
    OptStr,   // &str / ArgMarshal::OptStr (default "")
    OptNum,   // i64  / ArgMarshal::OptNum (default 0)
    OptBool,  // bool / ArgMarshal::OptBool (default true)
    JsonLit,  // &str / ArgMarshal::JsonLit
    JsonProj, // &str / ArgMarshal::JsonProj
    Json,     // &str / ArgMarshal::Json
    // N20e: a lib-layer sig that takes the Value BY VALUE (`mut obj:
    // serde_json::Value` — the callee mutates its own copy and returns it).
    // Lib-facade call sites clone the argument; the host-call path never
    // sees this tag (an awaited host call takes `&Value`).
    JsonOwned, // serde_json::Value (by value) / lib facade only
    // N23c: a lib-layer sig that takes a `&serde_json::Value` parameter
    // (`removeEmpty(obj)`, `isEmpty(v)` — util.js). The facade call site
    // passes the JSON value BY REFERENCE, not as a serialized string
    // (which is what plain `Json` does for the host-call wire format).
    JsonRef,
    Extra,   // &str / ArgMarshal::Extra
    DynArgs, // Vec<serde_json::Value> / ArgMarshal::DynArgs (run_fn_dyn only)
    // P3-3c-2: a transport-sig payload slot (`data: &P` — `P: Serialize`).
    // The param position this tag marks is consumed by lib_facade_call's
    // TRANSPORT arm only: every call site monomorphizes P itself (a
    // per-site struct literal / a typed payload var / `()` for null), so
    // no Value marshalling ever happens on this slot. Any other consumer
    // seeing this tag is an internal inconsistency (fail-closed).
    GenSer,
    // S3d pilot: a flipped facts-derived lib param (`extra: &S_..`). The
    // facade call site DESERIALIZES the Value-domain argument
    // (`from_value::<S_..>(..).unwrap_or_default()` — all-Option fields,
    // verified at derive); the callee's body rehydrates a Value local.
    // The struct NAME rides `NativeFn::param_structs` by index (this tag
    // is dataless). Sync rows only (the resolve step rejects an async
    // `param_structs` row).
    StructRef,
}

/// Return type.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Ret {
    Bool,    // Result<bool, String> (async) / bool (sync)
    Num,     // Result<i64, String> (async) / i64 (sync)
    Str,     // Result<String, String> (async) / String (sync)
    OptStr,  // Result<Option<String>, String> (async)
    Json,    // Result<serde_json::Value, String> (async) / serde_json::Value (sync)
    Unit,    // Result<(), String> (async) / no return (sync)
    Struct,  // Result<T, String> (async); T = the `[route_struct] name` type
    F64,     // f64 (sync only)
    VecStr,  // Vec<String> (sync only)
    OptJson, // Option<serde_json::Value> (sync only)
    // P0-4b: an optional string-list return (`Option<Vec<String>>`, sync
    // only) — sampleAIOfferList's null-when-not-sampled shape.
    OptVecStr,
    // S1b: an optional number return (`Option<i64>` — JSDoc `number|null`,
    // sync or async). getAgeFromIDCard's derived ret: the sig-retirement
    // path surfaced it (the spelling was impossible before).
    OptNum,
}

impl Ret {
    /// The name this variant carries in config (`ret = "Json"`), which is also
    /// the `JsType` vocabulary the awaited path parses.
    pub fn as_str(self) -> &'static str {
        match self {
            Ret::Bool => "Bool",
            Ret::Num => "Num",
            Ret::Str => "Str",
            Ret::OptStr => "OptStr",
            Ret::Json => "Json",
            Ret::Unit => "Unit",
            Ret::Struct => "Struct",
            Ret::F64 => "F64",
            Ret::VecStr => "VecStr",
            Ret::OptJson => "OptJson",
            Ret::OptVecStr => "OptVecStr",
            Ret::OptNum => "OptNum",
        }
    }
}

/// Which layer implements a host fn (see `DESIGN_host_minimization.md` §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Layer {
    /// A `Host` trait method: the consumer implements it (the default, and
    /// the only layer that appears in the generated `trait Host`).
    Primitive,
    /// A JS builtin in `js2rust_bridge::jsrt` — emitted as
    /// `js2rust_bridge::jsrt::<jsrt_path>(args[, tz])`, never in the trait.
    Jsrt,
    /// A derived fn in the project's `corpus_lib` — emitted as
    /// `corpus_lib::<rust_name>(host, args)`.
    Lib,
}

/// One Host function entry.
#[derive(Debug, Clone)]
pub struct NativeFn {
    // Core metadata
    pub js: Option<&'static str>, // JS camelCase name (None = no JS name)
    pub rust: &'static str,       // snake_case Rust method name
    pub src: &'static str,        // JS source module
    pub args: &'static [Arg],     // argument types
    pub ret: Ret,                 // return type
    pub r#async: bool,            // is async (await in JS)

    /// Which layer implements it. `Primitive` for everything that should
    /// still become a `trait Host` method.
    pub layer: Layer,
    /// `Layer::Jsrt`: path inside `js2rust_bridge::jsrt` (`date::year`).
    pub jsrt_path: &'static str,
    /// `Layer::Jsrt`: time-zone offset appended as the last argument.
    /// `None` = the builtin takes no zone.
    pub tz_offset_sec: Option<i64>,

    // Host trait generation
    pub section: Option<&'static str>, // section header text (emitted before this fn)
    pub doc: &'static [&'static str],  // doc comment lines (each → `    /// {line}\n`)
    pub params: &'static [&'static str], // Host trait parameter names

    // is_host_fn
    pub is_host: bool, // in is_host_fn set?

    /// 4b: which params (after `host`, parallel to `args`) the Rust sig
    /// takes as `Option<..>` — an R46-derived lib signature
    /// (`seconds: Option<i64>`). The facade marshalling wraps `Some(..)`
    /// there; empty/false keeps the historical behaviour.
    pub param_opt: &'static [bool],

    /// P3-3a: the boundary struct name a lib row's sig return spells
    /// (`ret_boundary_struct`, the parallel field of `ret` — which stays
    /// `Json`). The facade answers `Result<Option<S_..>, String>`; the
    /// call-site marshalling serializes it back into the Value domain
    /// until P3-3b flips consumers typed. Empty string = not a boundary
    /// row.
    pub ret_boundary_struct: &'static str,
    /// P3-3c: a transport sig row (`<P: Serialize, R: DeserializeOwned>`
    /// with an `Option<R>` return). The call sites monomorphize the
    /// generics per site once the row flips (A2); the per-site R evidence
    /// comes from the typing artifact's `(owner, var)` locals. Mutually
    /// exclusive with a non-empty `ret_boundary_struct`.
    pub ret_transport: bool,
    /// S3d pilot: the flipped param struct names, INDEX-ALIGNED to `args`
    /// (empty string = not flipped). `lib_facade_call`'s StructRef arm
    /// reads the name by argument index.
    pub param_structs: &'static [(usize, &'static str)],
}

// ============================================================================
// Knowledge base: corpus-specific host metadata (installed per process)
// ============================================================================

/// One awaited host-call entry: JS library fn → Host trait method.
///
/// `ret` is the name of the `JsType` variant the Rust translator expects
/// (`Bool` / `Json` / `OptStr` / `Num` / ...). It stays a string so this
/// module remains independent of the translator's type vocabulary.
#[derive(Debug, Clone, PartialEq)]
pub struct AwaitedCall {
    /// JS camelCase library fn name.
    pub js_name: String,
    /// Rust method on the `Host` trait.
    pub method: String,
    /// Per-argument marshalling; arg i must match (missing args → error).
    pub args: Vec<Arg>,
    /// 4b: whether the TARGET fn's Rust parameter i (after `host`) is an
    /// `Option<..>` — an R46-derived lib sig (`seconds: Option<i64>`); false
    /// (or index out of range) keeps the historical non-optional marshalling.
    pub param_opt: Vec<bool>,
    /// `JsType` variant name of the returned value.
    pub ret: String,
    /// JS source module the fn comes from (doc comment only).
    pub from: String,
}

/// How a table-driven call mapping lowers a plain JS call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallKind {
    /// `target` names a sync method on the `Host` trait; argument kinds come
    /// from that fn's `native_functions` entry.
    Host,
    /// `target` names a plain fn of the generated module; every argument is
    /// coerced to `&str`.
    Helper,
    /// `target` names a `rust_name` whose `native_functions` entry is
    /// `layer = "jsrt"`: the call lowers to
    /// `js2rust_bridge::jsrt::<jsrt_path>(..)` (plus the zone argument when
    /// the entry declares one). `ret` on the mapping is the JsType the
    /// translated local binds, which may differ from the entry's `ret`
    /// (`getCurrentTime` returns the ISO string the JS body builds, while
    /// `now_ms` yields the epoch millisecond number under it).
    Jsrt,
    /// `target` names a fn of the corpus-owned `src/corpus_lib.rs` (mounted
    /// into gen.rs via `#[path]`). The generated call passes the `&dyn Host`
    /// receiver first, then the arguments marshalled per the mapping's
    /// `args` kinds.
    Lib,
    /// Serialize the single argument to a JSON string — the JS
    /// `JSON.stringify` equivalent (`serde_json::to_string(&arg)` with an
    /// empty-string fallback).
    JsonStringify,
    /// util.js `objectToScript(obj)` — render the argument as a GraphQL
    /// **input literal** (bare keys), NOT JSON. The save documents embed
    /// these; `json_stringify` here would double-encode the document.
    ObjToScript,
    /// util.js `objectArrayToScript(objs)` — [`CallKind::ObjToScript`] over
    /// an array.
    ObjArrayToScript,
    /// The JS "empty object" test: true for an absent value, `null`, or an
    /// object with no members. Reads the argument's kept JSON value when it
    /// is a JSON-leaf local (the object identity lives in the keep chain).
    JsonIsEmptyObject,
    /// Case-insensitive membership test:
    /// `(arr).iter().any(|a| a.eq_ignore_ascii_case(target))`.
    CaseInsensitiveIncludes,
    /// An async Host method whose FIRST argument crosses tiers **by name** —
    /// a callback fn reference, which cannot travel as a value. `target` is
    /// the host method; the remaining arguments marshal to JSON values exactly
    /// like an awaited call. The result is fallible (`await?`).
    HostCbRef,
    /// A call returning a two-part object, split by the var-decl handler into
    /// one local per entry of `parts`. The JS variable stays in scope: member
    /// access redirects to the split locals. `target` is the host method; the
    /// first argument is JSON text (a literal, a module-level constant named
    /// `literal_const`, or a local bound from one), the rest JSON values.
    PairSplit,
}

/// How one local of a `pair_split` result is unpacked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitKind {
    /// A JSON array of strings → `Vec<String>` (`.length` reads the length).
    VecStr,
    /// The raw JSON value; `Null` when the key is absent.
    Json,
}

/// One local of a `pair_split` result.
#[derive(Debug, Clone, PartialEq)]
pub struct SplitPart {
    /// Local-name suffix appended to the JS variable name (`_input`).
    pub suffix: String,
    /// JSON key inside the returned object (`input`).
    pub key: String,
    pub kind: SplitKind,
}

/// One table-driven call lowering (`[[host.call_mappings]]`): a plain JS fn
/// call mapped onto a sync Host method, a generated helper, or a corpus_lib
/// fn.
#[derive(Debug, Clone, PartialEq)]
pub struct CallMapping {
    /// JS function name as called in the corpus.
    pub js: String,
    pub kind: CallKind,
    /// Host method name, helper fn name, or corpus_lib fn name.
    pub target: String,
    /// `JsType` variant name of the call's value.
    pub ret: String,
    /// Argument marshal kinds (`Str`/`Num`/... — see [`Arg`]). Empty for
    /// host kind = derive from the host fn's entry; empty for lib kind =
    /// no arguments.
    pub args: Vec<String>,
    /// `pair_split` only: how the returned object splits into locals. Empty
    /// for every other kind.
    pub parts: Vec<SplitPart>,
    /// `pair_split` only: the module-level `const <name> = {...}` whose JSON
    /// text the first argument may reference. Empty = no such constant.
    pub literal_const: String,
}

/// The host-function knowledge base of one project.
#[derive(Debug, Clone, Default)]
pub struct NativeKb {
    fns: Vec<NativeFn>,
    awaited: Vec<AwaitedCall>,
    extra_is_host: Vec<String>,
    call_mappings: Vec<CallMapping>,
    free_global_reads: Vec<String>,
    route_struct_name: String,
}

/// Whether each sig parameter (after `host`) is an `Option<..>`. A tiny
/// balanced-`<>` split of the param list — the sig grammar `parse_sig`
/// accepts has no tuples or fn pointers, so commas only appear at depth 0.
fn sig_param_opt(sig: &str) -> Vec<bool> {
    let Some(open) = sig.find('(') else {
        return Vec::new();
    };
    let close = sig[open..].find(')').map(|i| open + i).unwrap_or(sig.len());
    let mut depth = 0i32;
    let mut params = Vec::new();
    let mut cur = String::new();
    for ch in sig[open + 1..close].chars() {
        match ch {
            '<' => {
                depth += 1;
                cur.push(ch);
            }
            '>' => {
                depth -= 1;
                cur.push(ch);
            }
            ',' if depth == 0 => {
                params.push(cur.clone());
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    params.push(cur);
    // Skip the `host` param; the rest carry Option-ness by their type text.
    params
        .iter()
        .skip(1)
        .map(|p| p.contains("Option<"))
        .collect()
}

impl NativeKb {
    /// Build the knowledge base from the project's `[host]` config section.
    /// `route_struct_name` is `[route_struct] name` — the Rust type the
    /// `Struct` returns render. `decl_text` is the corpus's declaration file
    /// (`[host] decl_files`), whose `@function` blocks the primitive rows are
    /// derived from (M2b); `None` = derive nothing.
    pub fn from_config(cfg: &HostConfig, route_struct_name: &str, decl_text: Option<&str>) -> Self {
        let merged = crate::config::merged_host_fns(&cfg.native_functions, decl_text);
        let fns = from_entries(&merged);
        Self {
            route_struct_name: route_struct_name.to_string(),
            awaited: cfg
                .awaited_calls
                .iter()
                .map(|c| {
                    // Awaited marshalling defaults to the host row it dispatches
                    // to: `method` is the same trait fn, so its `args` and `ret`
                    // are the same declaration. Only rows whose JS wrapper
                    // genuinely differs spell them out.
                    let target = fns.iter().find(|f| f.rust == c.method);
                    let args = if c.args.is_empty() {
                        target.map(|f| f.args.to_vec()).unwrap_or_default()
                    } else {
                        c.args.iter().map(|a| parse_arg(a)).collect()
                    };
                    let ret = c.ret.clone().unwrap_or_else(|| {
                        target.map_or_else(|| "Json".to_string(), |f| f.ret.as_str().to_string())
                    });
                    // 4b: the target's ACTUAL Rust param Optionality comes
                    // from its sig text (the derived `Option<i64>` params of
                    // R46); the marshalling wraps Some(..) there.
                    let param_opt = cfg
                        .native_functions
                        .iter()
                        .find(|e| e.rust_name == c.method)
                        .and_then(|e| e.sig.as_deref())
                        .map(sig_param_opt)
                        .unwrap_or_default();
                    AwaitedCall {
                        js_name: c.js_name.clone(),
                        method: c.method.clone(),
                        args,
                        param_opt,
                        ret,
                        from: c.from.clone(),
                    }
                })
                .collect(),
            fns,
            extra_is_host: cfg.extra_is_host.clone(),
            free_global_reads: cfg.free_global_reads.clone(),
            call_mappings: cfg
                .call_mappings
                .iter()
                .map(|m| CallMapping {
                    js: m.js.clone(),
                    kind: match m.kind.as_str() {
                        "host" => CallKind::Host,
                        "helper" => CallKind::Helper,
                        "lib" => CallKind::Lib,
                        "jsrt" => CallKind::Jsrt,
                        "json_stringify" => CallKind::JsonStringify,
                        "object_to_script" => CallKind::ObjToScript,
                        "object_array_to_script" => CallKind::ObjArrayToScript,
                        "json_is_empty_object" => CallKind::JsonIsEmptyObject,
                        "case_insensitive_includes" => CallKind::CaseInsensitiveIncludes,
                        "host_cb_ref" => CallKind::HostCbRef,
                        "pair_split" => CallKind::PairSplit,
                        other => panic!(
                            "host.call_mappings `{}`: unknown kind `{other}` \
                             (host | helper | lib | jsrt | json_stringify | \
                             object_to_script | object_array_to_script | \
                             json_is_empty_object | case_insensitive_includes | \
                             host_cb_ref | pair_split)",
                            m.js
                        ),
                    },
                    target: m.target.clone(),
                    ret: m.ret.clone(),
                    // Type-zero (batch 4e): an unstated `args` derives from
                    // the merged target row — the CallMapping is a
                    // fully-resolved view, so consumers never re-derive. A
                    // genuinely argument-free target row is `[]`, which
                    // reads as "no arguments" for every kind.
                    args: if m.args.is_empty() {
                        merged
                            .iter()
                            .find(|e| e.rust_name == m.target)
                            .map(|e| e.args.clone())
                            .unwrap_or_default()
                    } else {
                        m.args.clone()
                    },
                    parts: m
                        .parts
                        .iter()
                        .map(|p| SplitPart {
                            suffix: p.suffix.clone(),
                            key: p.key.clone(),
                            kind: match p.kind.as_str() {
                                "vec_str" => SplitKind::VecStr,
                                "json" => SplitKind::Json,
                                other => panic!(
                                    "host.call_mappings `{}`: unknown part kind \
                                     `{other}` (vec_str | json)",
                                    m.js
                                ),
                            },
                        })
                        .collect(),
                    literal_const: m.literal_const.clone(),
                })
                .collect(),
        }
    }

    /// The Host trait surface (codegen input).
    pub fn fns(&self) -> &[NativeFn] {
        &self.fns
    }

    /// The awaited-call translation entries (`[host.awaited_calls]`).
    pub fn awaited_calls(&self) -> &[AwaitedCall] {
        &self.awaited
    }

    /// Names treated as host fns although absent from `native_functions`.
    pub fn extra_is_host(&self) -> &[String] {
        &self.extra_is_host
    }

    /// The table-driven call lowerings (`[host.call_mappings]`).
    pub fn call_mappings(&self) -> &[CallMapping] {
        &self.call_mappings
    }

    /// Resolve a plain JS call name to its table-driven lowering.
    pub fn call_mapping(&self, js: &str) -> Option<&CallMapping> {
        self.call_mappings.iter().find(|m| m.js == js)
    }

    /// The module-level constant names a `pair_split` mapping inlines
    /// (`literal_const` values). Empty without such a mapping.
    pub fn literal_consts(&self) -> Vec<&str> {
        self.call_mappings
            .iter()
            .map(|m| m.literal_const.as_str())
            .filter(|s| !s.is_empty())
            .collect()
    }

    /// Whether `name` is one of the `pair_split` literal constants — see
    /// [`NativeKb::literal_consts`].
    pub fn is_literal_const(&self, name: &str) -> bool {
        self.call_mappings
            .iter()
            .any(|m| !m.literal_const.is_empty() && m.literal_const == name)
    }

    /// N28: whether `name` is a whitelisted free-global read.
    pub fn is_free_global_read(&self, name: &str) -> bool {
        self.free_global_reads.iter().any(|n| n == name)
    }

    /// A host fn by its Rust method name (the `Host` trait surface).
    pub fn host_fn(&self, rust_name: &str) -> Option<&NativeFn> {
        self.fns.iter().find(|f| f.rust == rust_name)
    }

    /// A host fn by its JS call-site name (`js` field).
    pub fn js_fn(&self, js: &str) -> Option<&NativeFn> {
        self.fns.iter().find(|f| f.js == Some(js))
    }

    /// Check if a name is a registered host function for callee resolution.
    /// Includes host fns marked `is_host: true` plus `extra_is_host` names.
    pub fn is_host_fn(&self, name: &str) -> bool {
        if self.extra_is_host.iter().any(|n| n == name) {
            return true;
        }
        self.fns.iter().any(|f| f.is_host && f.rust == name)
    }

    /// Trailing default arguments needed to satisfy a host fn's `Opt*` params.
    ///
    /// The generated `Host` call takes the full arity, so a JS call that omits
    /// a defaulted argument would not compile. The call site is padded with the
    /// documented defaults instead.
    ///
    /// Returns `None` when no padding is needed, the fn is unknown, or a
    /// missing parameter is NOT optional — padding would then misalign the
    /// remaining arguments (e.g. `order_touch` / `pay_pay` have interleaved
    /// `Opt*` slots) and the lint reports the call instead.
    pub fn pad_host_opt_args(&self, rust_name: &str, actual: usize) -> Option<Vec<&'static str>> {
        let f = self.fns.iter().find(|f| f.rust == rust_name)?;
        if actual >= f.args.len() {
            return None;
        }
        let mut out = Vec::new();
        for arg in &f.args[actual..] {
            out.push(match arg {
                Arg::OptStr => "\"\"",
                Arg::OptNum => "0",
                Arg::OptBool => "true",
                _ => return None,
            });
        }
        Some(out)
    }

    /// Look up an awaited host call by JS name.
    pub fn awaited_host_call(&self, js_name: &str) -> Option<&AwaitedCall> {
        self.awaited.iter().find(|c| c.js_name == js_name)
    }

    /// Rust type name of the project's route struct (`[route_struct] name`).
    ///
    /// Falls back to the `Route` convention when the project did not set one,
    /// so a config that predates the field keeps generating the same code.
    pub fn route_struct_name(&self) -> &str {
        if self.route_struct_name.is_empty() {
            "Route"
        } else {
            &self.route_struct_name
        }
    }
}

// --- process-wide installation ----------------------------------------------

static ACTIVE: std::sync::OnceLock<&'static NativeKb> = std::sync::OnceLock::new();

/// Install the project knowledge base. Codegen and macro expansion install
/// exactly one per process; the first install wins and later ones are ignored.
pub fn install(kb: NativeKb) -> &'static NativeKb {
    let leaked: &'static NativeKb = Box::leak(Box::new(kb));
    match ACTIVE.set(leaked) {
        Ok(()) => leaked,
        Err(_) => ACTIVE.get().expect("set immediately above"),
    }
}

/// Install the knowledge base described by a `[host]` config section, plus the
/// project's route struct name (`[route_struct] name`) and the declaration
/// file text the primitive rows are derived from (M2b, `None` = no
/// derivation).
pub fn install_from_config(
    cfg: &HostConfig,
    route_struct_name: &str,
    decl_text: Option<&str>,
) -> &'static NativeKb {
    install(NativeKb::from_config(cfg, route_struct_name, decl_text))
}

/// The installed knowledge base, if one was installed.
pub fn active() -> Option<&'static NativeKb> {
    ACTIVE.get().copied()
}

/// Check if a name is a registered host function for callee resolution.
/// Names unknown to the installed table answer `false`.
pub fn is_host_fn(name: &str) -> bool {
    active().is_some_and(|kb| kb.is_host_fn(name))
}

/// Trailing default args for a host fn — see [`NativeKb::pad_host_opt_args`].
pub fn pad_host_opt_args(rust_name: &str, actual: usize) -> Option<Vec<&'static str>> {
    active().and_then(|kb| kb.pad_host_opt_args(rust_name, actual))
}

/// Look up an awaited host call by JS name — see [`NativeKb::awaited_host_call`].
pub fn awaited_host_call(js_name: &str) -> Option<&'static AwaitedCall> {
    active().and_then(|kb| kb.awaited_host_call(js_name))
}

/// Resolve a plain JS call name to its table-driven lowering —
/// see [`NativeKb::call_mapping`].
pub fn call_mapping(js: &str) -> Option<&'static CallMapping> {
    active().and_then(|kb| kb.call_mapping(js))
}

/// The `pair_split` literal constant names — see [`NativeKb::literal_consts`].
pub fn literal_consts() -> Vec<&'static str> {
    active().map(|kb| kb.literal_consts()).unwrap_or_default()
}

/// Whether `name` is a `pair_split` literal constant — see
/// [`NativeKb::is_literal_const`].
pub fn is_literal_const(name: &str) -> bool {
    active().is_some_and(|kb| kb.is_literal_const(name))
}

/// Whether `name` is a whitelisted free-global read (N28).
pub fn is_free_global_read(name: &str) -> bool {
    active().is_some_and(|kb| kb.is_free_global_read(name))
}

/// A host fn by its Rust method name — see [`NativeKb::host_fn`].
pub fn host_fn(rust_name: &str) -> Option<&'static NativeFn> {
    active().and_then(|kb| kb.host_fn(rust_name))
}

/// Emit a `layer = "jsrt"` call, or `None` when `rust_name` is not a jsrt
/// builtin (unknown, or still a `Host` trait primitive).
///
/// Both the bridge path and the time-zone offset come from the config entry,
/// so the translator never hardcodes a `js2rust_bridge::jsrt::…` name or a
/// `28800`. `args` are the already-translated argument expressions; the zone
/// (when the entry declares one) is appended last.
pub fn jsrt_call(rust_name: &str, args: &[String]) -> Option<String> {
    let f = host_fn(rust_name)?;
    if f.layer != Layer::Jsrt {
        return None;
    }
    let mut all: Vec<String> = args.to_vec();
    if let Some(tz) = f.tz_offset_sec {
        all.push(tz.to_string());
    }
    Some(format!(
        "js2rust_bridge::jsrt::{}({})",
        f.jsrt_path,
        all.join(", ")
    ))
}

/// A host fn by its JS call-site name, or `None` when unknown.
pub fn native_fn_by_js(js_name: &str) -> Option<&'static NativeFn> {
    active().and_then(|kb| kb.js_fn(js_name))
}

/// Emit a `layer = "lib"` call, or `None` when `rust_name` is not a
/// `corpus_lib` entry.
///
/// `corpus_lib` fns take the host as their first parameter, so the emitted
/// shape is `corpus_lib::save(host, code, input)` — identical to the old
/// trait form except for the callee, and identical to what the `kind = "lib"`
/// call mappings already emit (the bare `corpus_lib::` path resolves inside
/// the `gen` tree). `host` is the name every translated body
/// uses for its `&dyn Host`, so no plumbing is needed.
pub fn lib_call(rust_name: &str, args: &[String]) -> Option<String> {
    let f = host_fn(rust_name)?;
    if f.layer != Layer::Lib {
        return None;
    }
    let mut all: Vec<String> = Vec::with_capacity(args.len() + 1);
    all.push("host".to_string());
    all.extend(args.iter().cloned());
    // N16: a TRANSLATED lib fn lives in `src/gen/js/<mod>.rs`; anything the
    // lib layer failed to translate is fail-closed (its call sites gate out;
    // no handwritten fallback exists). The emitted prefix is fixed up in
    // one place so route bodies, lib-internal calls and mapping dispatch all
    // read the same table.
    Some(format!("lib_emit::{}({})", f.rust, all.join(", ")))
}

/// B7 translated-lib registry: `rust_name -> (js module token, rust_name)`.
/// Populated by the pipeline right after the lib layer translates (BEFORE
/// route bodies translate — the call-site prefix depends on it); empty (the
/// default) means every `layer = "lib"` call keeps its neutral `lib_emit::`
/// marker (N16 fail-closed), which keeps the low-level translators working
/// without an install step (probe suites).
static TRANSLATED_LIBS: std::sync::OnceLock<std::collections::HashMap<String, (String, String)>> =
    std::sync::OnceLock::new();

/// Install the translated-lib registry from the pipeline's lib pass.
/// `(rust_name, js module stem, rust_name)` triples — only TRANSLATED fns
/// enter the table; lib-layer failures fall back to the handwritten module.
pub fn install_translated_libs(entries: Vec<(String, String, String)>) {
    let map = entries
        .into_iter()
        .map(|(rust, module, rust2)| (rust, (module, rust2)))
        .collect();
    let _ = TRANSLATED_LIBS.set(map);
}

/// Whether `rust_name` resolved through the lib layer this run (present in
/// the [`TRANSLATED_LIBS`] registry). An empty registry (no lib pass ran,
/// e.g. expression probe suites) answers false for everything.
pub fn is_translated_lib(rust_name: &str) -> bool {
    TRANSLATED_LIBS
        .get()
        .is_some_and(|m| m.contains_key(rust_name))
}

/// Fail-closed gate probe (N16): does `js_name` lower to a lib fn that did
/// NOT translate this run? The handwritten fallback module no longer backs
/// untranslated lib fns, so every entry whose helper closure reaches such a
/// name must gate out (R2 `dependency_gate`) — a call site that slipped
/// through would emit a `lib_emit::` marker nothing resolves.
///
/// Lookup order mirrors the translator's own resolution: a
/// `[[host.call_mappings]]` row with `kind = "lib"` wins (its `target` is
/// the Rust name to check), then a `[[host.native_functions]]` row with
/// `layer = "lib"`. Names with no lib association (Host primitives, jsrt
/// builtins, route constructors) answer false.
pub fn is_untranslated_lib_callee(js_name: &str) -> bool {
    let Some(kb) = active() else {
        return false;
    };
    if let Some(m) = kb.call_mappings.iter().find(|m| m.js == js_name) {
        return matches!(m.kind, CallKind::Lib) && !is_translated_lib(&m.target);
    }
    match kb
        .fns()
        .iter()
        .find(|f| f.layer == Layer::Lib && f.js == Some(js_name))
    {
        Some(f) => !is_translated_lib(f.rust),
        None => false,
    }
}

/// Rewrite one `lib_emit::<name>(..)` call site (emitted by [`lib_call`])
/// into its target:
///
/// - routes/func body (`current_mod = None`): `js::<mod>::<rust>(..)` for a
///   translated fn;
/// - inside a js lib module (`current_mod = Some(mod)`): a bare name for a
///   same-module fn (the module already owns it), `super::<mod>::<rust>(..)`
///   for a sibling.
///
/// N16 fail-closed: an UNTRANSLATED lib name keeps its `lib_emit::` marker
/// unresolved. There is no handwritten fallback module anymore, so a marker
/// that survives into compiled output is a compile error (and the
/// `verify_gen` gate asserts the gen tree carries none) — the `dependency_gate`
/// is what guarantees translated bodies never reach this arm.
///
/// Route-context fixup for external callers (the `#[route]`/`#[func]`
/// proc macro): a handler body translated outside the pipeline reads lib
/// calls as `js::<mod>::f(..)`; unresolved markers stay neutral for the same
/// reason (probe suites assert on them without compiling).
pub fn switch_lib_emit(code: &str) -> String {
    switch_lib_emit_ctx(code, None)
}

pub(crate) fn switch_lib_emit_ctx(code: &str, current_mod: Option<&str>) -> String {
    if !code.contains("lib_emit::") {
        return code.to_string();
    }
    let table = TRANSLATED_LIBS.get();
    let mut out = String::with_capacity(code.len());
    let mut rest = code;
    while let Some(pos) = rest.find("lib_emit::") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + "lib_emit::".len()..];
        let name: String = after
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        let tail = &after[name.len()..];
        let replacement = match table.and_then(|t| t.get(&name)) {
            Some((module, rust)) => {
                let token = if crate::rust_translator::expr::rust_ident_is_keyword(module) {
                    format!("r#{module}")
                } else {
                    module.clone()
                };
                match current_mod {
                    None => format!("js::{token}::{rust}"),
                    Some(cur) if cur == module => rust.clone(),
                    Some(_) => format!("super::{token}::{rust}"),
                }
            }
            // Fail-closed: leave the neutral marker in place. In pipeline
            // output the gate + the lib cascade make this unreachable (and
            // verify_gen asserts it); in probe/macro mode the marker stays
            // inspectable without compiling.
            None => format!("lib_emit::{name}"),
        };
        out.push_str(&replacement);
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// The route struct's Rust type name — see [`NativeKb::route_struct_name`].
/// Answers the `Route` convention when no table is installed, so the
/// low-level translators keep working without an install step.
pub fn route_struct_name() -> &'static str {
    active().map_or("Route", |kb| kb.route_struct_name())
}

fn leak_str(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

/// Parse an argument-kind name (`Str`/`Num`/`JsonLit`/...); unknown names
/// fall back to `Str`. Also drives `[[host.call_mappings]]` `args` overrides.
pub fn parse_arg(name: &str) -> Arg {
    match name {
        "Num" => Arg::Num,
        "Float" => Arg::Float,
        "Bool" => Arg::Bool,
        "OptStr" => Arg::OptStr,
        "OptNum" => Arg::OptNum,
        "OptBool" => Arg::OptBool,
        "JsonLit" => Arg::JsonLit,
        "JsonProj" => Arg::JsonProj,
        "Json" => Arg::Json,
        "JsonOwned" => Arg::JsonOwned,
        "JsonRef" => Arg::JsonRef,
        "Extra" => Arg::Extra,
        "GenSer" => Arg::GenSer,
        "StructRef" => Arg::StructRef,
        "DynArgs" => Arg::DynArgs,
        _ => Arg::Str,
    }
}

fn parse_ret(name: &str) -> Ret {
    match name {
        "Num" => Ret::Num,
        "Str" => Ret::Str,
        "OptStr" => Ret::OptStr,
        "Json" => Ret::Json,
        "Unit" => Ret::Unit,
        "Struct" => Ret::Struct,
        "F64" => Ret::F64,
        "VecStr" => Ret::VecStr,
        "OptJson" => Ret::OptJson,
        "OptVecStr" => Ret::OptVecStr,
        "OptNum" => Ret::OptNum,
        _ => Ret::Bool,
    }
}

/// Build a `Vec<NativeFn>` (owned, leaked to 'static) from toml entries.
pub fn from_entries(entries: &[crate::config::NativeFnEntry]) -> Vec<NativeFn> {
    entries
        .iter()
        .map(|e| {
            let layer = match e.layer.as_deref() {
                None | Some("") | Some("primitive") => Layer::Primitive,
                Some("jsrt") => Layer::Jsrt,
                Some("lib") => Layer::Lib,
                Some(other) => panic!(
                    "native_functions `{}`: unknown layer `{other}` \
                     (expected primitive | jsrt | lib)",
                    e.rust_name
                ),
            };
            // Declaring `tz_offset_sec` is what makes the emitted call take a
            // zone argument — `0` is a real value (the wall-clock-UTC model),
            // not "unset". Zone-free builtins (`date_to_iso`, `parse`, `milli`)
            // simply omit the field.
            let tz = if layer == Layer::Jsrt {
                e.tz_offset_sec
            } else {
                None
            };
            NativeFn {
                js: e
                    .js_name
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|s| leak_str(s.to_string())),
                rust: leak_str(e.rust_name.clone()),
                src: leak_str(e.source.clone()),
                layer,
                jsrt_path: e
                    .jsrt_path
                    .as_deref()
                    .map(|s| leak_str(s.to_string()))
                    .unwrap_or(""),
                tz_offset_sec: tz,
                args: Box::leak(
                    e.args
                        .iter()
                        .map(|a| parse_arg(a))
                        .collect::<Vec<Arg>>()
                        .into_boxed_slice(),
                ),
                param_opt: Box::leak(
                    e.sig
                        .as_deref()
                        .map(sig_param_opt)
                        .unwrap_or_default()
                        .into_boxed_slice(),
                ),
                ret_boundary_struct: e
                    .ret_boundary_struct
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|s| leak_str(s.to_string()))
                    .unwrap_or(""),
                ret_transport: e.ret_transport,
                param_structs: Box::leak(
                    e.param_structs
                        .iter()
                        .enumerate()
                        .filter(|(_, s)| !s.is_empty())
                        .map(|(i, s)| (i, leak_str(s.clone())))
                        .collect::<Vec<(usize, &str)>>()
                        .into_boxed_slice(),
                ),
                ret: parse_ret(&e.ret),
                r#async: e.r#async,
                section: e
                    .section
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|s| leak_str(s.to_string())),
                doc: Box::leak(
                    e.doc
                        .iter()
                        .map(|d| leak_str(d.clone()))
                        .collect::<Vec<&'static str>>()
                        .into_boxed_slice(),
                ),
                params: Box::leak(
                    e.params
                        .iter()
                        .map(|p| leak_str(p.clone()))
                        .collect::<Vec<&'static str>>()
                        .into_boxed_slice(),
                ),
                is_host: e.is_host,
            }
        })
        .collect()
}

/// Map Arg to Host trait Rust parameter type string.
fn arg_to_rust_type(arg: Arg) -> &'static str {
    match arg {
        Arg::Str | Arg::OptStr | Arg::JsonLit | Arg::JsonProj | Arg::Json | Arg::Extra => "&str",
        // N20e: by-value Value params exist only on lib-layer sigs (which
        // splice their `sig` text verbatim — this mapping is never read for
        // them); a Host trait method would take `serde_json::Value`.
        // N23c: JsonRef is the same — lib-only `&Value` facade param.
        Arg::JsonOwned => "serde_json::Value",
        Arg::JsonRef => "serde_json::Value",
        Arg::Num | Arg::OptNum => "i64",
        Arg::Float => "f64",
        Arg::Bool | Arg::OptBool => "bool",
        Arg::DynArgs => "Vec<serde_json::Value>",
        // P3-3c-2: transport rows are lib-layer only (their `sig` text is
        // spliced verbatim); a Host trait method never carries a generic
        // payload slot.
        Arg::GenSer => "serde_json::Value",
        // S3d pilot: flipped lib-layer struct params (their `sig` text is
        // spliced verbatim); a Host trait method never appears for them.
        Arg::StructRef => "serde_json::Value",
    }
}

/// Map Ret to the Host trait's return type (inner type, without the `Result`
/// wrapper). `Struct` renders the project's route struct name.
fn ret_to_rust_type(ret: Ret, struct_name: &str) -> String {
    match ret {
        Ret::Bool => "bool".to_string(),
        Ret::Num => "i64".to_string(),
        Ret::Str => "String".to_string(),
        Ret::OptStr => "Option<String>".to_string(),
        Ret::Json => "serde_json::Value".to_string(),
        Ret::Unit => "()".to_string(),
        Ret::Struct => struct_name.to_string(),
        Ret::F64 => "f64".to_string(),
        Ret::VecStr => "Vec<String>".to_string(),
        Ret::OptJson => "Option<serde_json::Value>".to_string(),
        Ret::OptVecStr => "Option<Vec<String>>".to_string(),
        Ret::OptNum => "Option<i64>".to_string(),
    }
}

/// Generate a mechanical `impl Host for NoopHost` (smoke
/// tests / P2 probes): every async method returns an error, every sync
/// method returns the type's default. Used by the generated `runtime.rs`
/// so the global engine can be built and probed without a real backend.
pub fn gen_host_noop_impl(fns: &[NativeFn], struct_name: &str) -> String {
    let mut out = String::new();
    out.push_str("/// Host implementation whose every method is a stub.\n");
    out.push_str("/// Async methods error; sync methods return the default value.\n");
    out.push_str("pub struct NoopHost;\n\n");
    out.push_str("#[async_trait::async_trait]\n");
    out.push_str("impl Host for NoopHost {\n");
    for f in fns {
        // Same filter as `gen_host_trait`: implementing a method the trait
        // does not declare is a compile error, so the two must agree.
        if f.layer != Layer::Primitive {
            continue;
        }
        let mut params = String::new();
        for (pname, ptype) in f.params.iter().zip(f.args.iter()) {
            // Every stub body ignores its args (`Err(..)` / `Default::default()`
            // / `{}`), so each binds underscored (rustc unused_variables). An
            // impl method's param names need not match the trait declaration,
            // and a name already starting with `_` must NOT grow a second one
            // (rustc's non_snake_case rejects a `__` run).
            let pname = if pname.starts_with('_') {
                pname.to_string()
            } else {
                format!("_{pname}")
            };
            params.push_str(&format!(", {}: {}", pname, arg_to_rust_type(*ptype)));
        }
        let inner = ret_to_rust_type(f.ret, struct_name);
        if f.r#async {
            out.push_str(&format!(
                "    async fn {}(&self{}) -> Result<{}, String> {{\n",
                f.rust, params, inner
            ));
            out.push_str(
                "        Err(\"probe: host method not available in this context\".to_string())\n",
            );
            out.push_str("    }\n\n");
        } else if f.ret == Ret::Unit {
            out.push_str(&format!("    fn {}(&self{}) {{}}\n\n", f.rust, params));
        } else {
            out.push_str(&format!(
                "    fn {}(&self{}) -> {} {{\n",
                f.rust, params, inner
            ));
            out.push_str("        Default::default()\n");
            out.push_str("    }\n\n");
        }
    }
    out.push_str("}\n\n");
    out
}

// ============================================================================
// Generation: Host trait (gen.rs)
// ============================================================================

/// Generate the complete Host trait block as it appears in gen.rs.
/// `struct_name` is the `[route_struct] name` type the `Struct` returns render.
/// Returns the text from `// ====...` through the closing `}`.
pub fn gen_host_trait(fns: &[NativeFn], struct_name: &str) -> String {
    let mut out = String::new();

    // Header
    out.push_str(
        "// ============================================================================\n",
    );
    out.push_str("// Host interface — async functions injected by the Rust runtime\n");
    out.push_str("// Replaces: js/async.js (AsyncPub) + Rust globals (gql/sleep/debug/uuid)\n");
    out.push_str(
        "// ============================================================================\n\n",
    );
    out.push_str("/// Host interface providing the async functions that route handlers call.\n");
    out.push_str("///\n");
    out.push_str("/// The implementor bridges to the actual GraphQL backend.\n");
    out.push_str(
        "/// This replaces the JS `AsyncPub`/`SyncPub` imports and Rust-injected globals.\n",
    );
    out.push_str("#[async_trait::async_trait]\n");
    out.push_str("pub trait Host: Send + Sync {\n");

    for f in fns {
        // Only primitives are trait methods. A jsrt builtin lives in the
        // bridge and a lib fn in `corpus_lib`; emitting either here would
        // force every consumer to implement them again — the exact growth
        // this refactor removes.
        if f.layer != Layer::Primitive {
            continue;
        }
        // Section header
        if let Some(sec) = f.section {
            out.push_str("    ");
            out.push_str(sec);
            out.push_str("\n\n");
        }
        // Doc comments
        for line in f.doc {
            out.push_str("    /// ");
            out.push_str(line);
            out.push('\n');
        }
        // Method signature
        out.push_str("    ");
        if f.r#async {
            out.push_str("async ");
        }
        out.push_str("fn ");
        out.push_str(f.rust);
        out.push_str("(&self");
        for (pname, ptype) in f.params.iter().zip(f.args.iter()) {
            out.push_str(", ");
            out.push_str(pname);
            out.push_str(": ");
            out.push_str(arg_to_rust_type(*ptype));
        }
        // Return type
        let ret_ty = ret_to_rust_type(f.ret, struct_name);
        if f.r#async {
            out.push_str(") -> Result<");
            out.push_str(&ret_ty);
            out.push_str(", String>;\n\n");
        } else if f.ret == Ret::Unit {
            // sync Unit = no return type
            out.push_str(");\n\n");
        } else {
            out.push_str(") -> ");
            out.push_str(&ret_ty);
            out.push_str(";\n\n");
        }
    }

    // Close trait
    out.push_str("}\n\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AwaitedCallEntry, HostConfig, NativeFnEntry};

    fn entry(rust: &str, is_host: bool, args: &[&str], ret: &str) -> NativeFnEntry {
        NativeFnEntry {
            js_name: Some(rust.to_string()),
            rust_name: rust.to_string(),
            source: "test.js".to_string(),
            args: args.iter().map(|s| s.to_string()).collect(),
            ret: ret.to_string(),
            r#async: true,
            async_deferred: false,
            ret_boundary_struct: None,
            ret_transport: false,
            section: None,
            doc: Vec::new(),
            params: Vec::new(),
            is_host,
            layer: None,
            jsrt_path: None,
            tz_offset_sec: None,
            sig: None,
            absent_sentinels: std::collections::BTreeMap::new(),
            param_structs: Vec::new(),
        }
    }

    fn kb_with(fns: Vec<NativeFnEntry>) -> NativeKb {
        kb_with_awaited(
            fns,
            vec![AwaitedCallEntry {
                js_name: "loadThing".to_string(),
                method: "load_thing".to_string(),
                args: vec!["Str".to_string(), "JsonProj".to_string()],
                ret: Some("Json".to_string()),
                from: "test.js".to_string(),
            }],
        )
    }

    fn kb_with_awaited(fns: Vec<NativeFnEntry>, awaited: Vec<AwaitedCallEntry>) -> NativeKb {
        NativeKb::from_config(
            &HostConfig {
                native_functions: fns,
                awaited_calls: awaited,
                extra_is_host: vec!["new_date".to_string()],
                free_global_reads: Vec::new(),
                decl_files: Vec::new(),
                call_mappings: vec![crate::config::CallMappingEntry {
                    js: "touchThing".to_string(),
                    kind: "host".to_string(),
                    target: "touch_thing".to_string(),
                    ret: "Unit".to_string(),
                    args: vec![],
                    parts: vec![],
                    literal_const: String::new(),
                }],
                ..Default::default()
            },
            "Route",
            None,
        )
    }

    fn sample() -> NativeKb {
        kb_with(vec![
            entry("load_thing", true, &["Str", "JsonProj"], "Json"),
            entry("push_log", true, &["Str", "Str"], "Bool"),
            entry("internal_only", false, &["Str"], "Bool"),
            entry("opt_thing", true, &["Str", "OptStr", "OptNum"], "Bool"),
            entry("mixed_thing", true, &["Str", "OptStr", "Num"], "Bool"),
        ])
    }

    #[test]
    fn is_host_fn_honours_the_is_host_flag_and_extras() {
        let kb = sample();
        assert!(kb.is_host_fn("load_thing"));
        assert!(kb.is_host_fn("push_log"));
        assert!(kb.is_host_fn("new_date"), "extra_is_host name");
        assert!(!kb.is_host_fn("internal_only"), "is_host: false");
        assert!(!kb.is_host_fn("no_such_fn"));
    }

    #[test]
    fn awaited_host_call_looks_up_by_js_name() {
        let kb = sample();
        let c = kb.awaited_host_call("loadThing").expect("js name present");
        assert_eq!(c.method, "load_thing");
        assert_eq!(c.args, vec![Arg::Str, Arg::JsonProj]);
        assert_eq!(c.ret, "Json");
        assert!(kb.awaited_host_call("unknownJsName").is_none());
    }

    #[test]
    fn awaited_call_inherits_args_and_ret_from_its_host_row() {
        // Awaited marshalling defaults to the trait method it dispatches to, so
        // a row only spells `args` / `ret` when the JS wrapper differs.
        let kb = kb_with_awaited(
            vec![entry("load_thing", true, &["Str", "JsonProj"], "Json")],
            vec![
                AwaitedCallEntry {
                    js_name: "deriveMe".to_string(),
                    method: "load_thing".to_string(),
                    args: Vec::new(),
                    ret: None,
                    from: "test.js".to_string(),
                },
                AwaitedCallEntry {
                    js_name: "overrideMe".to_string(),
                    method: "load_thing".to_string(),
                    args: Vec::new(),
                    ret: Some("Bool".to_string()),
                    from: "test.js".to_string(),
                },
            ],
        );

        let d = kb.awaited_host_call("deriveMe").expect("derived row");
        assert_eq!(d.args, vec![Arg::Str, Arg::JsonProj], "from host row");
        assert_eq!(d.ret, "Json", "from host row");

        let o = kb.awaited_host_call("overrideMe").expect("explicit row");
        assert_eq!(o.args, vec![Arg::Str, Arg::JsonProj], "args still derived");
        assert_eq!(o.ret, "Bool", "explicit ret wins over the host row");
    }

    #[test]
    fn pad_host_opt_args_only_pads_trailing_defaults() {
        let kb = sample();
        assert_eq!(
            kb.pad_host_opt_args("opt_thing", 1),
            Some(vec!["\"\"", "0"])
        );
        assert_eq!(kb.pad_host_opt_args("opt_thing", 3), None, "complete call");
        assert_eq!(
            kb.pad_host_opt_args("mixed_thing", 1),
            None,
            "a required arg after an optional one cannot be padded safely"
        );
    }

    #[test]
    fn call_mappings_resolve_by_js_name() {
        let kb = sample();
        let m = kb.call_mapping("touchThing").expect("mapped by name");
        assert_eq!(m.kind, CallKind::Host);
        assert_eq!(m.target, "touch_thing");
        assert_eq!(m.ret, "Unit");
        assert!(kb.call_mapping("no_such_call").is_none());
    }

    #[test]
    fn install_from_config_exposes_the_same_answers() {
        let cfg = HostConfig {
            native_functions: vec![entry("load_thing", true, &["Str"], "Json")],
            awaited_calls: Vec::new(),
            extra_is_host: Vec::new(),
            free_global_reads: Vec::new(),
            call_mappings: Vec::new(),
            decl_files: Vec::new(),
            ..Default::default()
        };
        let kb = NativeKb::from_config(&cfg, "Route", None);
        assert!(kb.is_host_fn("load_thing"));
        // The project entry rides on top of the bridge's built-in jsrt
        // registry (M2a): one project fn + every registry builtin.
        let builtin = js2rust_bridge::host_registry::JSRT_HOST_FNS_TOML
            .matches("[[native_functions]]")
            .count();
        assert_eq!(kb.fns().len(), 1 + builtin);
        assert!(kb.host_fn("load_thing").is_some());
        assert!(kb.host_fn("parse_date_ms").is_some(), "jsrt builtin merged");
    }
}
