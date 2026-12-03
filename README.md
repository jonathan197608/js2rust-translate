---
AIGC:
  ContentProducer: '001191110102MAD55U9H0F10002'
  ContentPropagator: '001191110102MAD55U9H0F10002'
  Label: '1'
  ProduceID: 'c6d62941-46cf-4d2f-8ca1-0a895ecb89ae'
  PropagateID: 'c6d62941-46cf-4d2f-8ca1-0a895ecb89ae'
  ReservedCode1: '89fb961a-d8ab-416d-b6ee-9dda69e34668'
  ReservedCode2: '89fb961a-d8ab-416d-b6ee-9dda69e34668'
---

# js2rust-translate

Build-time JavaScript → Rust translator with a
compile-time bridge, plus the `cargo xtranslate` tooling that drives
corpus inference and code generation.

`js2rust` parses a JS corpus (route/func scripts), type-checks GraphQL
projections against your schema, and translates each script through a
two-tier fallback: **JS→Rust static translation → JS→Rhai mechanical
translation**. A file that neither tier can translate is dropped from the
dispatch table and reported as a warning. The generated code drops into your
crate via the companion macros in
[`js2rust-bridge-macro`](https://crates.io/crates/js2rust-bridge-macro).

## Quick start

The libraries are published; the tool is not. Vendor the whole tree
as a git subtree at `tools/js2rust-translate` in your corpus project and
wire the path dependencies (`js2rust`, `js2rust-jsrt`, `js2rust-bridge`,
`js2rust-bridge-macro`).

1. Describe your project in `js2rust.toml` (corpus dirs, GraphQL schema,
   Host functions — see your corpus project's `js2rust.toml`
   for a full reference; every section has built-in defaults).

2. Run the offline codegen (scan → gate → translate → generate):

   ```text
   cargo run --manifest-path tools/js2rust-translate/Cargo.toml \
     -p cargo-xtranslate -- xtranslate codegen --config js2rust.toml
   ```

   This writes `gen.rs` / `types.rs` / `dispatch.rs` / per-source handler
   modules / `.rhai` scripts / `manifest.json` into your output dir.

3. Wire the output into your crate with the `bridge!` macro (from
   `js2rust-bridge-macro`):

   ```rust,ignore
   js2rust_bridge_macro::bridge! { config: "js2rust.toml" }
   // expands to: pub mod gen { include!(...output/gen.rs) }
   //             + include_bytes!(manifest.json) dependency sentinel
   ```

4. For single files without the offline step, translate inside macro
   expansion:

   ```rust,ignore
   #[js2rust_bridge_macro::func(
       config = "js2rust.toml",
       source = "func/create_sms.js",
       scope = "gen",
   )]
   async fn create_sms(_req: &str, _host: &str) {}
   ```

   The macro runs the same Rust→Rhai translation tiers at compile time,
   replaces the stub with the real handler, and tracks the JS source /
   config / schema so edits trigger recompiles.

## Runtime

The Rhai runtime bridge lives in the dedicated **`js2rust-bridge`** crate:
`rt` (`run_rhai_func` / `run_rhai_route` + a process-wide AST cache),
`host_bridge` (`RhaiHostBridge`, Dynamic↔JSON conversion), the declarative
`host_reg!` macro, and the embedded `prelude::PRELUDE_CORE`. Generated
handler code references `js2rust_bridge::...` only, so downstream crates
that merely run translated code depend on `js2rust-bridge` (rhai +
serde_json) — this translator crate is a build-time tool.

The three-tier runtime itself is defined by *your* generated `Host`
trait (driven by the `[host]` section of `js2rust.toml` — single source
of truth), so the crate stays project-agnostic.

## Layout

- `js2rust` (root crate) — the translator library (emission pipeline
  + build support).
- `js2rust-jsrt` — the JavaScript builtins (`Date`, `RegExp`, small pure
  helpers) as plain Rust functions: no I/O, no globals, no panics, the
  time zone a parameter. The `date` module is pure integer math with zero
  dependencies (`default-features = false`).
- `js2rust-bridge` — the runtime bridge: the JSON value boundary
  (`host_bridge`), the JS string codecs (`prelude_native`) and a re-export
  of `js2rust-jsrt` as `jsrt`, so generated handlers keep their
  `js2rust_bridge::jsrt::*` paths.
- `js2rust-bridge-macro` — `bridge!`, `#[func]`, `#[route]`.

The layout is flat: the library is the root package, with `jsrt/`,
`bridge/`, `bridge-macro/` and the `xtranslate/` tool (`cargo xtranslate`)
beside it.
The corpus project is NOT in this repository — it lives on the consumer
side and vendors this tree as a git subtree. MIT licensed.