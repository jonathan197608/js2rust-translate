# Changelog

## js2rust-jsrt 0.1.0 / js2rust-bridge 0.1.1 (2026-12-04)

### jsrt is its own crate

- **New crate `js2rust-jsrt`**: the JavaScript builtins (`Date`, `RegExp`,
  the small pure helpers) moved out of `js2rust-bridge` into a standalone
  crate, so downstream evaluators (e.g. `js2rust-predicate`) call one shared
  implementation instead of re-implementing the builtins.
  - `date` is unconditional pure integer math — **zero dependencies** with
    `default-features = false`; MSRV 1.85 tracks the oldest consumer gate.
  - `misc` and `regex` stay cargo features (serde_json / regex), on by
    default.
  - **Two `Date.parse` policies, one calendar core**: the lenient
    wall-clock `parse` (invalid → `0`, zone suffix ignored — the corpus
    contract) and the new `parse_strict(src, wall_tz_sec)` (invalid →
    `None`, suffix honoured, quickjs/V8-verified grammar — the predicate
    contract, previously duplicated in `js2rust-predicate`). Both epochs
    assemble through the shared `from_ymd`, so the policies cannot drift.
- `js2rust-bridge` 0.1.1 re-exports the crate as `jsrt`; generated
  `js2rust_bridge::jsrt::<path>` paths are unchanged and the direct
  `regex` dependency is gone (it rides the jsrt feature).
- Verified: workspace fmt / clippy `-D warnings` / tests green (jsrt 32,
  bridge 23 — the 25 moved module tests keep their assertions);
  `xtranslate infer --stage b` still byte-identical (md5
  `f29f59d6b662e013666809c7949555bf`); `xtranslate codegen` unchanged
  (the single expected delta in the reference corpus stays the known
  desensitised emission line).

## 0.5.0 (2026-12-03)

### Repository restructuring

- New home: **js2rust-translate** (formerly the `crates/` workspace of the
  `js2rust` repository, which is now archived). Flat layout: the library is
  the root package; `bridge/`, `bridge-macro/` and the `xtranslate/` tool sit
  beside it. Fresh history — trace older changes in the archived `js2rust`
  repository.
- **New entry point `cargo xtranslate`** (`cargo-xtranslate`, `publish =
  false`): one directory per subcommand —
  - `xtranslate infer` — the phase-1 bypass analyzer (former `sv-typing`
    binary): slot/constraint inference, repair ticket, JSDoc suggestions,
    roots and alignment reports.
  - `xtranslate codegen` — the full offline pipeline (former
    `js2rust codegen`).
  - `xtranslate init`, `xtranslate survey`, `xtranslate expand`,
    `xtranslate version`.
  The old `js2rust` / `sv-typing` binaries are removed; scripts port by
  renaming the invocation.
- The example corpus project is **out of this repository**. A consumer
  project vendors the tree as a git subtree (`tools/js2rust-translate`) and
  wires `js2rust` / `js2rust-bridge` / `js2rust-bridge-macro` via path
  dependencies; the artifacts (typing JSON, ticket, suggestions, roots,
  alignment) are generated inside the corpus project.
- Publishing: the three libraries keep their crates.io releases;
  `cargo-xtranslate` itself is never published.
- Desensitization: all internal project names and machine-specific paths are
  genericised; CI enforces the scan.

### Verified equivalence (against the reference corpus)

- `xtranslate infer --stage b` reproduces the typing JSON byte-for-byte
  (md5 `f29f59d6b662e013666809c7949555bf`, 957 fns / 16733 slots / 4
  problems) and the four markdown artifacts; the only intended deltas are
  the two report title lines that no longer carry the internal project
  name.
- `xtranslate codegen` leaves the generated tree with zero diff.
- Workspace gates: fmt, clippy `-D warnings`, all tests (200 lib + 70
  inference) green.
