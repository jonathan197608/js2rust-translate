//! The host *declaration* surface — `@function` blocks in the corpus's
//! declaration files.
//!
//! A corpus's `data/js/` holds two very different kinds of code:
//!
//! - a **declaration** file (`js/rust.js`): JSDoc blocks only —
//!   `/** @function gql  @param {string} query @returns {Promise<string>} */`
//!   and no function body anywhere in the file. These names exist in JS only
//!   as *calls*; the runtime injects them. `gql` / `gql_complete` are the
//!   whole point: `async.js::graphql` is `JSON.parse(await gql(query))`.
//! - the corpus's own **JS library** (`async.js`, `sync.js`, `util.js`,
//!   `redis.js`, ...). Their functions *have bodies* and *call* the
//!   declaration surface. `async.js::graphql` / `::save` / `::load` are
//!   library code: `graphql` is two statements on top of `gql`, and `save` /
//!   `load` post GraphQL mutations. They are **translatable** — they belong in
//!   `corpus_lib`, not in the `Host` trait.
//!
//! So the arbiter is neither "which file is it in" nor "does it carry a
//! `@function` tag" (the library tags itself too, for its own docs) — it is
//! **a declaration with no body**. [`parse`] reads the surface; [`cross_check`]
//! then reports, in both directions, where `[[host.native_functions]]`
//! disagrees with it.
//!
//! # Deriving a host row from a declaration (M2b)
//!
//! The declaration file is the corpus's own JS and is **not** modified: it
//! carries only `@function` / `@param {type}` / `@return {type}` — the classic
//! JSDoc shape. [`row`] turns one such block into the fields it can state
//! ([`HostRow`]); everything else takes the documented default:
//!
//! | field | default |
//! |---|---|
//! | `rust_name` / `js_name` | the declared name |
//! | `source` | `"decl"` |
//! | `args` / `params` | from `@param`, in order (see [`arg_kind`]) |
//! | `ret` | `@return` (missing = `Unit`); `Promise<T>` unwraps to `T` |
//! | `async` | whether `@return` says `Promise<…>` |
//! | `doc` | the block's un-tagged prose |
//! | `is_host` / `decls` | `true` / `true` |
//! | `layer` / `section` | `primitive` / none |
//!
//! Anything a project needs to say beyond that — a `DynArgs` marshalling, a
//! section header, a `lib` layer — is **a project override in
//! `js2rust.toml`**, not an extra tag in the corpus.

use std::collections::BTreeSet;

/// One `@function` declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decl {
    /// JS fn name as written after `@function` (`gql`, `isValidCode`).
    pub name: String,
    /// 1-based line of the `@function` tag, for diagnostics.
    pub line: usize,
}

/// A declaration that survived the body filter: a host fn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostDecl {
    /// JS name the corpus calls (`gql`).
    pub name: String,
    /// Line of the `@function` tag.
    pub line: usize,
}

/// A `@function` name that turns out to have a function body in the same
/// file — library code that documented itself, not a host fn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShadowedByName {
    /// The JS name (`save`, `load`, `graphql`).
    pub name: String,
}

/// The result of scanning one declaration file.
#[derive(Debug, Clone, Default)]
pub struct Surface {
    /// Declarations with no body → the host surface.
    pub hosts: Vec<HostDecl>,
    /// Declarations the same file also implements → corpus library code.
    pub shadowed: Vec<ShadowedByName>,
}

/// One host fn derived from a declaration block (M2b) — the fields a
/// `[[host.native_functions]]` row needs. Field values stay `String` so this
/// module keeps no dependency on the config types.
///
/// A block can only state a name, its parameters and its return type; every
/// other field is the default documented at the top of this module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostRow {
    /// JS-facing name (`js_name`) = the declared name.
    pub js_name: String,
    /// snake_case Rust name — the declared name (a project row may rename it).
    pub rust_name: String,
    /// Argument kinds in order (`@param` types mapped through [`arg_kind`]).
    pub args: Vec<String>,
    /// Return kind (`@return` mapped through [`ret_kind`]); `Unit` when the
    /// block states none.
    pub ret: String,
    /// `@return {Promise<…>}` — every JS call site awaits this host fn.
    pub is_async: bool,
    /// The block's un-tagged prose lines, in order.
    pub doc: Vec<String>,
    /// Parameter names, in order.
    pub params: Vec<String>,
    /// Did the block state a `@return`/`@returns` at all? Silence is not a
    /// claim: a block without the tag asserts nothing about await semantics
    /// (P2 consistency skips the async comparison for such rows).
    pub states_return: bool,
}

impl HostRow {
    /// Does the declared name differ from the derived `rust_name`? Only then
    /// does a row need to spell a `js_name` at all.
    pub fn js_name_differs(&self) -> bool {
        !self.js_name.is_empty() && self.js_name != self.rust_name
    }

    /// Does this declaration describe the table row identified by
    /// `rust_name` / `js_name`? Either spelling counts: the declaration file
    /// writes the JS name (`isValidCode`) while the table keys on the Rust
    /// name (`is_valid_code`), and a project row may spell either.
    pub fn matches_row(&self, rust_name: &str, js_name: Option<&str>) -> bool {
        rust_name == self.rust_name
            || rust_name == snake_case(&self.js_name)
            || js_name.is_some_and(|j| j == self.js_name)
    }
}

/// `camelCase` → `snake_case`; a name that already has underscores, or none of
/// the casing clues, is returned untouched.
///
/// A declaration file spells the JS-facing name (`isValidCode`), while the
/// table keys host fns by the snake_case Rust name (`is_valid_code`). This is
/// the bridge between the two, so a jsrt builtin whose `rust_name` is
/// `is_valid_code` is *recognised* by its declared `isValidCode` instead of
/// being duplicated as a second primitive row.
pub fn snake_case(name: &str) -> String {
    if name.contains('_') {
        return name.to_string();
    }
    let mut out = String::with_capacity(name.len() + 4);
    for (i, c) in name.char_indices() {
        if c.is_ascii_uppercase() {
            if i != 0 {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// Map a JSDoc `@param`/`@return` type to a host-table `Arg` kind.
///
/// `object` / `Object` / `*` / `any` / anything unrecognised all map to `Json`
/// — the JSON literal the translator already handles.
fn arg_kind(ty: &str) -> String {
    let raw = ty.trim();
    // `T|null` / `T|undefined` unions are the JSDoc spellings of "optional"
    // (PLAN_init_jsdoc.md §6) — fold them onto the same path as `T?`.
    let union_stripped = raw
        .strip_suffix("|null")
        .or_else(|| raw.strip_suffix("|undefined"));
    let t = union_stripped.unwrap_or(raw);
    let opt = union_stripped.is_some()
        || t.ends_with('?')
        || t.starts_with("Optional")
        || t.starts_with("optional");
    let base = t.trim_end_matches('?');
    let lowered = base.to_lowercase();
    let kind = if lowered.starts_with("promise") {
        "Json"
    } else if base == "string" || base == "String" {
        "Str"
    } else if base == "number" || base == "int" || base == "integer" {
        "Num"
    } else if base == "boolean" || base == "bool" {
        "Bool"
    } else if base == "Array" {
        // A bare `Array` in this corpus has meant a list of strings; a
        // parameterized one gets inspected below.
        "VecStr"
    } else if let Some(inner) = base
        .strip_prefix("Array<")
        .and_then(|s| s.strip_suffix('>'))
    {
        let inner = inner.trim();
        if inner == "string" || inner == "String" {
            "VecStr"
        } else {
            // Array<{...}> / Array<Object> / Array<number> are JSON payloads.
            "Json"
        }
    } else if let Some(inner) = base.strip_suffix("[]") {
        let inner = inner.trim();
        if inner == "string" || inner == "String" {
            "VecStr"
        } else {
            "Json"
        }
    } else {
        "Json"
    };
    match (opt, kind) {
        (true, "Str") => "OptStr",
        (true, "Num") => "OptNum",
        (true, "Bool") => "OptBool",
        (true, "Json") => "OptJson",
        (true, "VecStr") => "Json",
        (_, k) => k,
    }
    .to_string()
}

/// Map a JSDoc `@return` type to a host-table `Ret` kind. `@return {void}`
/// and a missing type both mean `Unit`; `Promise<T>` unwraps to `T`.
fn ret_kind(ty: &str) -> String {
    let t = ty.trim();
    if t.is_empty() || t == "void" || t == "undefined" || t == "Unit" {
        return "Unit".to_string();
    }
    // Case-insensitive `Promise<…>` unwrapping (corpus also writes
    // `{promise<string>}` — PLAN_init_jsdoc.md §6).
    let inner =
        if t.len() > "promise<".len() && t.ends_with('>') && t[..8].to_lowercase() == "promise<" {
            Some(t["promise<".len()..t.len() - 1].trim().to_string())
        } else {
            None
        };
    if let Some(inner) = inner {
        if inner.is_empty() {
            return "Unit".to_string();
        }
        return ret_kind(&inner);
    }
    match t.trim_end_matches('?') {
        "string" | "String" => "Str",
        "number" | "int" | "integer" => "Num",
        "boolean" | "bool" => "Bool",
        // `object`/`Object` is JSDoc, not a host-table `Ret` name — the arg
        // side (`arg_kind`) maps it to `Json`; the return side must too
        // (anything else falls through the uppercase arm verbatim and the
        // host table misreads it).
        "object" | "Object" => "Json",
        "Array" | "VecStr" => "VecStr",
        other => {
            // `string[]` / `Object[]` return-position lists (PLAN_init_jsdoc §6).
            if let Some(inner) = other.strip_suffix("[]") {
                let inner = inner.trim();
                if inner == "string" || inner == "String" {
                    return "VecStr".to_string();
                }
                return "Json".to_string();
            }
            // Already a host-table name (`Json`, `OptJson`, `Struct`, ...)?
            if other.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
                other
            } else {
                "Json"
            }
        }
    }
    .to_string()
}

impl Decl {
    /// Derive this declaration's declaration block into a full host row.
    ///
    /// `block` is the raw JSDoc body of the block that carries this
    /// declaration (see [`parse_blocks`]). [`row`] does the work.
    pub fn to_row(&self, block: &str) -> HostRow {
        row(self, block)
    }
}

/// Every `/** ... */` block in `source` that carries `@function`, in source
/// order: `(decl, block body)`. The block body keeps its `*` decoration so
/// tag parsing and `@doc` text can both work from it.
pub fn parse_blocks(source: &str) -> Vec<(Decl, String)> {
    let mut out: Vec<(Decl, String)> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for (name, line, body) in doc_blocks(source) {
        if seen.insert(name.clone()) {
            out.push((Decl { name, line }, body));
        }
    }
    out
}

/// Derive a full host row from one declaration + its JSDoc block.
///
/// Reads exactly three tags — `@function` (the name, already in `decl`),
/// `@param {type} name` and `@return`/`@returns {type}` — plus the block's
/// un-tagged prose as the doc. Anything else in the block is ignored: the
/// corpus is not asked to spell config fields.
pub fn row(decl: &Decl, block: &str) -> HostRow {
    let mut r = HostRow {
        js_name: decl.name.clone(),
        rust_name: decl.name.clone(),
        args: Vec::new(),
        ret: "Unit".to_string(),
        is_async: false,
        doc: Vec::new(),
        params: Vec::new(),
        states_return: false,
    };
    let mut saw_return = false;
    for raw in block.split('\n') {
        let t = raw.trim_start().trim_start_matches('*').trim();
        let Some(rest) = t.strip_prefix('@') else {
            // Un-tagged prose inside the block is a doc line.
            if !t.is_empty() {
                r.doc.push(t.to_string());
            }
            continue;
        };
        let (tag, text) = match rest.find(char::is_whitespace) {
            Some(i) => (&rest[..i], rest[i..].trim()),
            None => (rest, ""),
        };
        match tag {
            "param" => {
                let (ty, name) = split_typed(text);
                r.args.push(arg_kind(&ty));
                r.params.push(name);
            }
            "return" | "returns" => {
                let (ty, _) = split_typed(text);
                saw_return = true;
                // `Promise<T>` is the JS spelling of "this call is awaited";
                // it unwraps to the resolved type.
                let awaited = ty.trim().starts_with("Promise");
                r.is_async |= awaited;
                r.ret = ret_kind(&ty);
            }
            // `@function NAME` restates the name `decl` already carries; the
            // tag reference table at the top of a declaration file is outside
            // any block and never reaches here.
            _ => {}
        }
    }
    if !saw_return {
        r.ret = "Unit".to_string();
    }
    r.states_return = saw_return;
    // A `@param` without a name (or one trailing a nameless type) must not
    // produce an empty parameter label.
    while r.params.last().is_some_and(|p| p.is_empty()) && !r.args.is_empty() {
        r.params.pop();
        r.args.pop();
    }
    r
}

/// Split `{type} name` / `type name` into `(type, name)`.
fn split_typed(text: &str) -> (String, String) {
    let t = text.trim();
    if let Some(rest) = t.strip_prefix('{') {
        if let Some(close) = rest.find('}') {
            let ty = rest[..close].to_string();
            let name = rest[close + 1..].trim().to_string();
            return (ty, name);
        }
    }
    match t.split_once(char::is_whitespace) {
        Some((ty, name)) => (ty.to_string(), name.trim().to_string()),
        None => (t.to_string(), String::new()),
    }
}

/// Extract every `@function NAME` from one JS source, in source order.
///
/// Only `/** ... */` blocks count (a `//` line comment or a template literal
/// carrying `@function` is ignored), and duplicates collapse onto the first.
pub fn parse(source: &str) -> Vec<Decl> {
    let mut out: Vec<Decl> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for (name, line, _) in doc_blocks(source) {
        if seen.insert(name.clone()) {
            out.push(Decl { name, line });
        }
    }
    out
}

/// `@function NAME` occurrences with their 1-based line and enclosing block,
/// doc blocks only.
fn doc_blocks(source: &str) -> Vec<(String, usize, String)> {
    let mut out: Vec<(String, usize, String)> = Vec::new();
    let bytes = source.as_bytes();
    let mut i = 0usize;
    let mut line = 1usize;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        // Only `/**` opens a JSDoc block (`/*` and `//` are ignored).
        if bytes[i] == b'/' && i + 2 < bytes.len() && bytes[i + 1] == b'*' && bytes[i + 2] == b'*' {
            let start_line = line;
            let body_start = i + 3;
            let Some(rel_end) = source[body_start..].find("*/") else {
                break;
            };
            let body = &source[body_start..body_start + rel_end];
            for (off, body_line) in body.split('\n').enumerate() {
                if let Some(name) = function_tag(body_line) {
                    out.push((name, start_line + off, body.to_string()));
                }
            }
            line += source[i..body_start + rel_end + 2].matches('\n').count();
            i = body_start + rel_end + 2;
            continue;
        }
        i += 1;
    }
    out
}

/// `@function NAME` at the start of `text` (after `*` / whitespace decoration).
fn function_tag(text: &str) -> Option<String> {
    let t = text.trim_start().trim_start_matches('*').trim_start();
    let rest = t.strip_prefix("@function")?;
    // `@functionFoo` is a different tag; a name must follow.
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let name: String = rest
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '$')
        .collect();
    if name.is_empty() {
        return None;
    }
    // A tag reference table (`@function NAME  host 函数名（必填...）`) documents
    // the syntax; its ALL-CAPS placeholder is not a declaration.
    if name.len() > 1 && name.chars().all(|c| c.is_ascii_uppercase() || c == '_') {
        return None;
    }
    Some(name)
}

/// Does `name` have a function BODY somewhere in `source`?
///
/// The declaration file's own `@function` names (`gql`, `debug`, `uuid`)
/// appear once, in a doc block, and never as `function name(` — that is the
/// whole difference between "the runtime provides this" and "this file
/// implements it". The shapes a corpus uses:
///
/// - `function name(` / `async function name(`
/// - `name = function` / `name = async function` / `name = (...) =>`
///
/// The match is on whole identifiers, so `graphql` does not match
/// `graphqlComplete`.
pub fn has_body(source: &str, name: &str) -> bool {
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '$';
    let mut from = 0usize;
    while let Some(rel) = source[from..].find(name) {
        let at = from + rel;
        from = at + name.len();
        // Left boundary: must not continue a longer identifier.
        if source[..at].chars().next_back().is_some_and(ident) {
            continue;
        }
        let after = &source[at + name.len()..];
        // Right boundary + the tail that makes it a declaration.
        let tail = after.trim_start();
        let body_here = if let Some(rest) = tail.strip_prefix('(') {
            // `name(...)  {`  — a function declaration; skip the params.
            rest.find(')')
                .map(|close| rest[close + 1..].trim_start().starts_with('{'))
                .unwrap_or(false)
        } else if let Some(rest) = tail.strip_prefix('=') {
            // `name = function` / `name = async function` / `name = (...) =>`
            let r = rest.trim_start();
            r.starts_with("function")
                || r.starts_with("async function")
                || r.starts_with('(')
                || r.starts_with("async (")
        } else {
            false
        };
        if body_here {
            return true;
        }
    }
    false
}

/// Scan one declaration file: which `@function` names are the host surface,
/// and which ones the file itself implements.
pub fn surface(source: &str) -> Surface {
    let mut out = Surface::default();
    for d in parse(source) {
        if has_body(source, &d.name) {
            out.shadowed.push(ShadowedByName { name: d.name });
        } else {
            out.hosts.push(HostDecl {
                name: d.name,
                line: d.line,
            });
        }
    }
    out
}

/// Scan one declaration file and derive a host row for every body-less
/// declaration (M2b): the corpus config becomes a derivation of `rust.js`
/// rather than 11 hand-maintained table rows.
pub fn derived_rows(source: &str) -> Vec<HostRow> {
    let mut out: Vec<HostRow> = Vec::new();
    for (decl, block) in parse_blocks(source) {
        if has_body(source, &decl.name) {
            continue;
        }
        out.push(row(&decl, &block));
    }
    out
}

/// Every documented name in `source`, with or without a body (P2): the input
/// to the JSDoc ⇄ table consistency check. Library files self-document their
/// own functions, so unlike [`derived_rows`] this keeps the shadowed blocks —
/// duplicates collapse onto the first block, same as [`parse_blocks`].
pub fn jsdoc_rows(source: &str) -> Vec<HostRow> {
    parse_blocks(source)
        .into_iter()
        .map(|(decl, block)| row(&decl, &block))
        .collect()
}

/// One direction of disagreement between the declared surface and the
/// `[[host.native_functions]]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mismatch {
    /// Declared with no body (= a real host fn), but no `native_functions`
    /// entry — the generated trait has no method for it.
    Missing { name: String, line: usize },
    /// Has a primitive `native_functions` entry, but the declaration file never
    /// declares it with no body. Either it is corpus-derived (the library
    /// implements it → it belongs in `corpus_lib`) or the entry's `js_name`
    /// is misspelled.
    Inflated { rust_name: String },
    /// A primitive row whose `@function` name the library file implements —
    /// the clearest form of inflation: the body exists, so it is translatable
    /// JS, not an injected primitive.
    Shadowed { rust_name: String, name: String },
    /// JSDoc `@param` count ≠ the table row's `args.len()` — the type
    /// contract disagrees on how many values a call marshals (severity:
    /// error).
    ArityDrift {
        name: String,
        jsdoc: usize,
        toml: usize,
    },
    /// JSDoc `@returns {Promise<…>}` and the table row's `async` flag
    /// disagree (severity: error).
    AsyncDrift {
        name: String,
        jsdoc_async: bool,
        toml_async: bool,
    },
    /// A `@param` name differs from the table row's `params` label at the
    /// same index (severity: warning — labels only, marshalling unaffected).
    ParamNameDrift {
        name: String,
        index: usize,
        jsdoc: String,
        toml: String,
    },
}

impl Mismatch {
    /// Human-readable one-liner (used by the pipeline report). Severity is
    /// spelled out: arity/async drift breaks the type contract (error);
    /// a parameter-name drift only mislabels it (warning).
    pub fn describe(&self) -> String {
        match self {
            Mismatch::Missing { name, line } => format!(
                "`{name}` is declared @function with no body (line {line}) but has no \
                 [[host.native_functions]] entry — the trait cannot serve the call"
            ),
            Mismatch::Inflated { rust_name } => format!(
                "`{rust_name}` is a primitive row the declaration file never declares — \
                 corpus-derived code does not belong in the trait"
            ),
            Mismatch::Shadowed { rust_name, name } => format!(
                "`{rust_name}` (js `{name}`) has a function body in the library — it is \
                 translatable code, not a host primitive"
            ),
            Mismatch::ArityDrift { name, jsdoc, toml } => format!(
                "error: `{name}` JSDoc states {jsdoc} @param(s) but the table row marshals \
                 {toml} arg(s) — the type contract disagrees"
            ),
            Mismatch::AsyncDrift {
                name,
                jsdoc_async,
                toml_async,
            } => format!(
                "error: `{name}` JSDoc {} but the table row is async={toml_async} — \
                 await semantics disagree",
                if *jsdoc_async {
                    "states Promise<…>"
                } else {
                    "states no Promise"
                }
            ),
            Mismatch::ParamNameDrift {
                name,
                index,
                jsdoc,
                toml,
            } => format!(
                "warning: `{name}` @param #{index} name is `{jsdoc}` but the table row \
                 labels it `{toml}`"
            ),
        }
    }
}

/// The config-agnostic view of one `native_functions` row that
/// [`consistency_check`] reads. The caller (config.rs) projects its typed
/// entries onto this so `host_decl` stays free of config-type dependencies.
#[derive(Debug, Clone, Copy)]
pub struct TableRow<'a> {
    /// The JS-facing name the corpus calls (`js_name`, falling back to
    /// `rust_name` when the row has none).
    pub name: &'a str,
    /// The row's marshalled argument kinds, in order.
    pub args: &'a [String],
    /// The row's parameter labels (may be empty — labels are optional).
    pub params: &'a [String],
    /// The row's `async` flag.
    pub is_async: bool,
}

/// JSDoc ⇄ table consistency (PLAN_init_jsdoc.md §7, P2): for every name
/// documented by a JSDoc block **and** present in the table, check that the
/// two agree on arity (error), await semantics (error) and parameter labels
/// (warning). Names absent from the table are the existing `cross_check`'s
/// jurisdiction (existence), not this one's; rows without JSDoc are
/// unchecked (nothing to compare against).
///
/// Rows whose args were themselves derived from the same JSDoc trivially
/// agree — the caller should not hand them in.
pub fn consistency_check(rows: &[HostRow], entries: &[TableRow<'_>]) -> Vec<Mismatch> {
    let mut out = Vec::new();
    for r in rows {
        let Some(e) = entries.iter().find(|e| e.name == r.js_name) else {
            continue;
        };
        // Arity: only when the row actually states its args. A row with no
        // args and no sig is under-specified, not disagreeing.
        if !e.args.is_empty() && e.args.len() != r.args.len() {
            out.push(Mismatch::ArityDrift {
                name: r.js_name.clone(),
                jsdoc: r.args.len(),
                toml: e.args.len(),
            });
        }
        // Await semantics: a JSDoc Promise must match the async flag. Skip
        // when the JSDoc block states no @return at all — silence there is
        // not a claim of sync.
        if r.states_return && r.is_async != e.is_async {
            out.push(Mismatch::AsyncDrift {
                name: r.js_name.clone(),
                jsdoc_async: r.is_async,
                toml_async: e.is_async,
            });
        }
        // Labels: only comparable when both sides name their parameters and
        // the counts line up (an arity error already reported above).
        if e.params.len() == r.params.len() && !e.params.is_empty() && e.args.len() == r.args.len()
        {
            for (i, (j, t)) in r.params.iter().zip(e.params.iter()).enumerate() {
                if j != t {
                    out.push(Mismatch::ParamNameDrift {
                        name: r.js_name.clone(),
                        index: i + 1,
                        jsdoc: j.clone(),
                        toml: t.clone(),
                    });
                }
            }
        }
    }
    out
}

/// Rows that are primitive *by nature* but that no declaration file can state
/// — the Rust-tier schedule entries, not functions the JS corpus calls.
///
/// `now_ms` (the `Date.now()` lowering), `global_get` / `global_set` (the
/// mutable top-level store), `run_fn_dyn` (the helper dispatcher) and
/// `verify_func_template` (the by-reference callback host) are emitted by
/// the translator at fixed points; no JS source ever calls them, so asking
/// `js/rust.js` to declare them was the thing to remove.
const SCHEDULE_PRIMITIVES: &[&str] = &[
    "now_ms",
    "global_get",
    "global_set",
    "run_fn_dyn",
    "verify_func_template",
];

/// Compare the declared surface against the trait surface.
///
/// `hosts` = the body-less `@function` names from every declaration file.
/// `shadowed` = `@function` names those files implement themselves.
/// `entries` = `(rust_name, layer, js_name)` for every `native_functions` row.
///
/// Only rows whose layer is `primitive` (by declaration; `jsrt` / `lib` name
/// a *lowering target*, not a trait method) are checked.
pub fn cross_check(
    hosts: &[HostDecl],
    shadowed: &[ShadowedByName],
    entries: &[(String, String, Option<String>)],
) -> Vec<Mismatch> {
    let mut out = Vec::new();
    let host_names: BTreeSet<&str> = hosts.iter().map(|h| h.name.as_str()).collect();
    let shadow_names: BTreeSet<&str> = shadowed.iter().map(|s| s.name.as_str()).collect();

    // Direction 1: declared host with no table row. A row matches when
    // EITHER of its names equals the declared one — the declaration file
    // spells the transport-level name (`gql_complete`) while the table row
    // may carry the JS-facing camelCase (`gqlComplete`).
    for h in hosts {
        let hit = entries
            .iter()
            .any(|(rust, _, js)| js.as_deref().is_some_and(|j| j == h.name) || rust == &h.name);
        if !hit {
            out.push(Mismatch::Missing {
                name: h.name.clone(),
                line: h.line,
            });
        }
    }

    // Direction 2: primitive rows the surface does not back. Same
    // either-name rule in reverse: the row is backed when its rust_name or
    // its js_name appears among the body-less declarations.
    for (rust, layer, js) in entries {
        if layer != "primitive" {
            continue;
        }
        let backed = |n: &str| host_names.contains(n);
        if backed(rust) || js.as_deref().is_some_and(backed) {
            continue;
        }
        // A schedule entry has no caller in JS by definition: the translator
        // is the only one that emits it.
        if SCHEDULE_PRIMITIVES.contains(&rust.as_str()) {
            continue;
        }
        let name = js.as_deref().unwrap_or(rust.as_str());
        if shadow_names.contains(name) {
            out.push(Mismatch::Shadowed {
                rust_name: rust.clone(),
                name: name.to_string(),
            });
        } else {
            out.push(Mismatch::Inflated {
                rust_name: rust.clone(),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_reads_only_doc_blocks() {
        let src = r#"
/** @function gql
 *  @param {string} query
 *  @returns {Promise<string>}
 * */

// @function notADecl  (line comment)
/** @function debug
 *  @param {string} message
 * */
"#;
        let got: Vec<String> = parse(src).into_iter().map(|d| d.name).collect();
        assert_eq!(got, ["gql", "debug"]);
    }

    #[test]
    fn parse_rejects_the_function_foo_prefix() {
        assert!(parse("/** @functionFoo bar */").is_empty());
    }

    #[test]
    fn parse_reports_source_lines() {
        let src = "/** a */\n/** @function x */\n/**\n * @function y\n */\n";
        let got = parse(src);
        assert_eq!(got[0].line, 2);
        assert_eq!(got[1].line, 4);
    }

    #[test]
    fn parse_dedups_repeated_declarations() {
        assert_eq!(parse("/** @function a */\n/** @function a */\n").len(), 1);
    }

    #[test]
    fn a_declaration_without_a_body_is_a_host_fn() {
        let s = surface("/** @function gql */\n");
        assert_eq!(s.hosts.len(), 1);
        assert!(s.shadowed.is_empty());
    }

    #[test]
    fn a_declaration_with_a_body_is_library_code() {
        // The exact shape of `async.js`: documented AND implemented.
        let s = surface(
            "/**\n * @function graphql\n */\nasync function graphql(query) {\n  return 1;\n}\n",
        );
        assert!(s.hosts.is_empty());
        assert_eq!(s.shadowed[0].name, "graphql");
    }

    #[test]
    fn has_body_matches_whole_identifiers_only() {
        // `graphqlComplete` must not count as a body for `graphql`.
        let src = "async function graphqlComplete(q) { return q; }";
        assert!(!has_body(src, "graphql"));
        assert!(has_body(src, "graphqlComplete"));
    }

    #[test]
    fn has_body_recognises_assignment_forms() {
        assert!(has_body("const f = function (a) { return a; };", "f"));
        assert!(has_body("const f = async function (a) { return a; };", "f"));
        assert!(has_body("const f = (a) => a;", "f"));
        assert!(has_body("g = async (a) => a;", "g"));
        assert!(!has_body("const g = 1;", "f"));
    }

    #[test]
    fn cross_check_flags_three_shapes() {
        let hosts = parse("/** @function gql */\n/** @function uuid */\n")
            .into_iter()
            .map(|d| HostDecl {
                name: d.name,
                line: d.line,
            })
            .collect::<Vec<_>>();
        let shadowed = vec![ShadowedByName {
            name: "save".to_string(),
        }];
        let entries = vec![
            (
                "graphql".to_string(),
                "primitive".to_string(),
                Some("gql".to_string()),
            ),
            (
                "uuid".to_string(),
                "primitive".to_string(),
                Some("uuid".to_string()),
            ),
            (
                "save".to_string(),
                "lib".to_string(),
                Some("save".to_string()),
            ),
            (
                "query_employee".to_string(),
                "lib".to_string(),
                Some("queryEmployee".to_string()),
            ),
            (
                "redis_get".to_string(),
                "lib".to_string(),
                Some("redisGet".to_string()),
            ),
        ];
        let ms = cross_check(&hosts, &shadowed, &entries);
        assert!(ms.is_empty(), "{ms:?}");

        // Drop `uuid` from the table → Missing.
        let without_uuid: Vec<_> = entries
            .iter()
            .filter(|(r, _, _)| r != "uuid")
            .cloned()
            .collect();
        let ms = cross_check(&hosts, &shadowed, &without_uuid);
        assert!(matches!(&ms[0], Mismatch::Missing { name, .. } if name == "uuid"));

        // Declare a host the table serves but the surface cannot back.
        let hosts2 = vec![HostDecl {
            name: "gql".to_string(),
            line: 1,
        }];
        // The Shadowed shape needs a primitive row whose js_name is a
        // shadowed library fn; flip `save` back to primitive for the probe.
        let mut entries2 = entries.clone();
        entries2[2].1 = "primitive".to_string();
        let ms = cross_check(&hosts2, &shadowed, &entries2);
        assert!(ms.contains(&Mismatch::Inflated {
            rust_name: "uuid".to_string()
        }));
        assert!(ms.contains(&Mismatch::Shadowed {
            rust_name: "save".to_string(),
            name: "save".to_string()
        }));
        // A lib row is a lowering target, never a trait method → ignored.
        assert!(!ms.iter().any(|m| matches!(
            m,
            Mismatch::Inflated { rust_name } if rust_name == "redis_get"
        )));
    }

    // ---- M2b: deriving a host row from a declaration block ----

    #[test]
    fn row_derives_types_params_and_async() {
        let src =
            "/** @function gql\n *  @param {string} query\n *  @returns {Promise<string>}\n */\n";
        let (decl, block) = parse_blocks(src).remove(0);
        let r = row(&decl, &block);
        assert_eq!(r.js_name, "gql");
        assert_eq!(r.rust_name, "gql");
        assert_eq!(r.args, ["Str"]);
        assert_eq!(r.params, ["query"]);
        assert_eq!(r.ret, "Str", "Promise<string> unwraps to Str");
        assert!(r.is_async, "Promise<…> means the call site awaits");
    }

    // ---- type-mapping gaps (PLAN_init_jsdoc.md §6) ----

    #[test]
    fn arg_kind_treats_null_union_as_optional() {
        assert_eq!(arg_kind("string|null"), "OptStr");
        assert_eq!(arg_kind("number|null"), "OptNum");
        assert_eq!(arg_kind("boolean|undefined"), "OptBool");
        assert_eq!(arg_kind("Object|null"), "OptJson");
    }

    #[test]
    fn arg_kind_inspects_array_parameterization() {
        assert_eq!(arg_kind("string[]"), "VecStr");
        assert_eq!(arg_kind("Array<string>"), "VecStr");
        assert_eq!(arg_kind("Array<Object>"), "Json");
        assert_eq!(arg_kind("Array<{code: string}>"), "Json");
        assert_eq!(arg_kind("number[]"), "Json");
        assert_eq!(
            arg_kind("Array"),
            "VecStr",
            "bare Array keeps its corpus meaning"
        );
    }

    #[test]
    fn arg_kind_normalizes_promise_case() {
        assert_eq!(arg_kind("promise<string>"), "Json");
    }

    #[test]
    fn ret_kind_normalizes_promise_case_and_lists() {
        assert_eq!(ret_kind("promise<string>"), "Str");
        assert_eq!(ret_kind("Object"), "Json");
        assert_eq!(ret_kind("object"), "Json");
        assert_eq!(ret_kind("string[]"), "VecStr");
        assert_eq!(ret_kind("Object[]"), "Json");
        assert_eq!(ret_kind("Promise<>"), "Unit");
    }

    #[test]
    fn row_reads_prose_as_doc_and_ignores_other_tags() {
        let src = "/** @function x\n \
                    *  A host call.\n \
                    *  @param {number} delay_ms\n \
                    *  @return {Promise<>}\n \
                    *  @async true\n \
                    *  @section // --- Rust globals ---\n */\n";
        let (decl, block) = parse_blocks(src).remove(0);
        let r = row(&decl, &block);
        assert_eq!(r.args, ["Num"]);
        assert_eq!(r.ret, "Unit", "Promise<> is Unit");
        assert!(r.is_async);
        assert_eq!(r.doc, ["A host call."], "only un-tagged prose is doc");
    }

    #[test]
    fn row_optional_types_and_void() {
        let src = "/** @function x\n \
                    *  @param {string?} a\n \
                    *  @param {number?} b\n \
                    *  @return {void}\n */\n";
        let (decl, block) = parse_blocks(src).remove(0);
        let r = row(&decl, &block);
        assert_eq!(r.args, ["OptStr", "OptNum"]);
        assert_eq!(r.ret, "Unit");
        assert!(!r.is_async, "a plain @return is not awaited");
    }

    #[test]
    fn row_without_return_is_sync_unit() {
        let src = "/** @function now_ms */\n";
        let (decl, block) = parse_blocks(src).remove(0);
        let r = row(&decl, &block);
        assert_eq!(r.ret, "Unit");
        assert!(!r.is_async);
        assert!(r.args.is_empty() && r.params.is_empty());
    }

    #[test]
    fn derived_rows_skips_implemented_declarations() {
        let src = "/** @function host_fn */\n/** @function lib_fn */\nasync function lib_fn(a) { return a; }\n";
        let rows = derived_rows(src);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].js_name, "host_fn");
    }

    #[test]
    fn snake_case_bridges_declared_and_rust_spellings() {
        assert_eq!(snake_case("isValidCode"), "is_valid_code");
        assert_eq!(snake_case("isPreview"), "is_preview");
        assert_eq!(snake_case("gql"), "gql");
        assert_eq!(snake_case("now_ms"), "now_ms");
    }

    #[test]
    fn matches_row_accepts_either_spelling() {
        let src = "/** @function isValidCode\n *  @param {string} code\n *  @return {bool}\n */\n";
        let (decl, block) = parse_blocks(src).remove(0);
        let r = row(&decl, &block);
        assert!(r.matches_row("is_valid_code", Some("isValidCode")));
        assert!(r.matches_row("is_valid_code", None));
        assert!(r.matches_row("isValidCode", None));
        assert!(!r.matches_row("is_preview", Some("isPreview")));
    }

    fn entry<'a>(
        name: &'a str,
        args: &'a [String],
        params: &'a [String],
        is_async: bool,
    ) -> TableRow<'a> {
        TableRow {
            name,
            args,
            params,
            is_async,
        }
    }

    #[test]
    fn consistency_check_flags_arity_async_and_names() {
        let src = "/** @function save\n *  @param {string} code\n *  @param {string} input\n *  @returns {Promise<string>}\n */\n";
        let rows = jsdoc_rows(src);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].states_return);

        // Everything agrees → no drift.
        let args = vec!["Str".to_string(), "Str".to_string()];
        let params = vec!["code".to_string(), "input".to_string()];
        let es = vec![entry("save", &args, &params, true)];
        assert!(consistency_check(&rows, &es).is_empty());

        // Arity disagrees → error.
        let short = vec!["Str".to_string()];
        let es = vec![entry("save", &short, &params, true)];
        let ms = consistency_check(&rows, &es);
        assert_eq!(ms.len(), 1);
        assert!(
            matches!(&ms[0], Mismatch::ArityDrift { name, jsdoc: 2, toml: 1 } if name == "save"),
            "{ms:?}"
        );
        assert!(ms[0].describe().starts_with("error:"));

        // Await semantics disagree → error.
        let es = vec![entry("save", &args, &params, false)];
        let ms = consistency_check(&rows, &es);
        assert_eq!(ms.len(), 1);
        assert!(
            matches!(&ms[0], Mismatch::AsyncDrift { name, jsdoc_async: true, toml_async: false } if name == "save"),
            "{ms:?}"
        );

        // A mislabeled parameter → warning, one per differing index.
        let wrong = vec!["code".to_string(), "payload".to_string()];
        let es = vec![entry("save", &args, &wrong, true)];
        let ms = consistency_check(&rows, &es);
        assert_eq!(ms.len(), 1);
        assert!(
            matches!(&ms[0], Mismatch::ParamNameDrift { name, index: 2, jsdoc, toml }
                if name == "save" && jsdoc == "input" && toml == "payload"),
            "{ms:?}"
        );
        assert!(ms[0].describe().starts_with("warning:"));
    }

    #[test]
    fn consistency_check_skips_silence_and_underspecified_rows() {
        // No @return tag: the block states nothing about await semantics, so
        // an async row must NOT be flagged.
        let silent = jsdoc_rows("/** @function load\n *  @param {string} code\n */\n");
        let args = vec!["Str".to_string()];
        let params = vec!["code".to_string()];
        let es = vec![entry("load", &args, &params, true)];
        assert!(
            consistency_check(&silent, &es).is_empty(),
            "{:?}",
            consistency_check(&silent, &es)
        );

        // A row with no args at all is under-specified on arity, not
        // disagreeing — but its async flag is still a stated claim, so it is
        // compared (and an async row passes; sync would be a real drift).
        let documented = jsdoc_rows(
            "/** @function f\n *  @param {string} a\n *  @returns {Promise<string>}\n */\n",
        );
        let none: Vec<String> = Vec::new();
        let es = vec![entry("f", &none, &none, true)];
        assert!(consistency_check(&documented, &es).is_empty());
        let es = vec![entry("f", &none, &none, false)];
        let ms = consistency_check(&documented, &es);
        assert!(matches!(&ms[0], Mismatch::AsyncDrift { .. }), "{ms:?}");

        // A name absent from the table is cross_check's jurisdiction, not ours.
        let es: Vec<TableRow<'_>> = Vec::new();
        assert!(consistency_check(&documented, &es).is_empty());

        // jsdoc_rows keeps blocks WITH a body (lib self-documentation).
        let src = "/** @function util\n *  @param {string} s\n *  @returns {string}\n */\nfunction util(s) { return s; }\n";
        let rows = jsdoc_rows(src);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].js_name, "util");
    }
}
