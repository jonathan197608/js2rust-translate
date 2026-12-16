# Changelog

## js2rust 0.5.5 (2026-12-16)

> Companion crates: js2rust-jsrt 0.1.2 ships (the depth-1 `flat`); bridge
> 0.1.2 and bridge-macro 0.19.1 are unchanged; bridge-macro's `js2rust`
> constraint stays `^0.5.2`, which 0.5.5 satisfies.

### vendor sync: boundary machinery + static-value retirement

Ports the vendoring host's accumulated translator wave (batches P0..S3):

- **Boundary machinery**: `boundary_sig` mechanizes the S/M/T/X judgment
  (Value never escapes) and `boundary_emit` ships the struct definitions;
  the call-site census feeds typed payload consumption; generic transport
  sigs (`<P, R>`) bind per-site evidence — wire forwarders infer per
  site, no unification, no canon merge.
- **Static-value retirement on facts**: nine host sigs retire; obj-shaped
  rets keep their struct name; JSDoc `@returns` fields complete the stub
  structs (D-11); the staged transport render is pure, so no-drift builds
  stop rewriting (S3a).
- **Param naming (D-12)**: params with complete field evidence take their
  struct name; evidence wins, a single bottom member keeps the param
  dynamic, and class names never broadcast (no reverse name borrowing).
- **First param-struct ABI row (S3d)**: call sites marshal the struct, the
  signature stays Value-free, the body hydrates via `to_value`.
- **jsrt**: depth-1 `Array.prototype.flat` (ES 23.1.3.13, lenient
  non-array receivers collapse to the empty array).

Corpus-recon tests now take the typing artifact path from the
`JS2RUST_TYPING_ARTIFACT` env var (the public tree carries no corpus);
the corpus-coupled integration tests stay in the vendoring host repo.
The desensitization scan stays green.

Gates: cargo fmt --all --check; clippy --workspace --all-targets -D warnings;
cargo test --workspace (487 passed).

## js2rust 0.5.4 (2026-12-06)

> Companion crates unchanged (jsrt 0.1.1, bridge 0.1.2, bridge-macro 0.19.1).
> **0.5.3 is yanked**: its published source carried a customer project name in
> two comments, which this release removes. Nothing else changes.

### desensitization

- Two source comments named a customer project: `src/corpus_archive.rs`
  (the direct-corpus layout note) and `src/rust_translator/regression_tests.rs`
  (the `CardJsonOwned` contract note). Both now say "vendored corpus" /
  "内网语料". The repo's CI `desensitization scan` had been red since the
  0.5.3 corpus commit for exactly these two lines; it is green again.
- No functional change: comments only, `cargo test --workspace` still 444.

## js2rust 0.5.3 (2026-12-06)

> Companion crates unchanged (jsrt 0.1.1, bridge 0.1.2, bridge-macro 0.19.1).
> bridge-macro's `js2rust` constraint stays `^0.5.2`, which 0.5.3 satisfies, so
> only the root crate ships.

### corpus / init (fail-closed)

- **Corpus presence is fail-closed; zip restore becomes opt-in.**
  `prepare_corpus` dispatches on `[corpus] restore_archive` (default `false`)
  and is wired into all four corpus-reading entry points (pipeline entry,
  `init`, `xtranslate infer`, `xtranslate survey`). `false` runs
  `corpus_present_check`: the configured root must exist and hold at least one
  `.js` file, otherwise a hard error naming the root — no `.zip` is ever
  touched. `true` keeps the legacy N50 restore from the sibling `<root>.zip`.
  The direct-layout corpus (`root = "../../graph"`) previously failed
  downstream with a vaguer error when the tree was missing or emptied, and a
  stray unrelated `<root>.zip` next to the config would be silently extracted
  as the corpus. Pinned by three presence states plus a dispatch test (flag
  `false` wins over an existing stray zip; flag `true` restores).
  `CONFIG_GUIDE` documents both modes and rewrites N50 as the opt-in path.
- `init`: bootstrap skips the presence check. Bootstrap explores a
  not-yet-configured project where an absent corpus is the normal starting
  point; applying the reconcile-time check there fired the corpus error before
  the write was attempted and broke the "write failure must surface" path.

### emit (mixed str vec / closure shapes)

- **Mixed str vec borrows only next to string literals** (`expr/literal.rs`).
  When the array carries at least one string-literal member, a `Str`-typed
  non-literal member borrows (`&var`) and an `OptStr` member borrows via
  `as_deref().unwrap_or("")`, so `vec!["order", "form_type", form_type]`
  unifies as `Vec<&str>` instead of mixing `&'static str` with `String`
  (E0308). An all-variable vec (`[a, b]`, `[format!(..), x]`) keeps members
  owned, because borrowing there breaks the `Vec<String>` sinks (`extend`,
  typed locals, `collect`) and leaves borrows on temporaries. The vec is
  consumed in the same statement, so NLL keeps the borrows alive. Pinned by
  `mixed_str_vec_borrows_string_members`.
- `stmt/assign.rs`: the `VecStr` → `JsonVec` sink now maps elements with
  `(*s).to_string()`, which handles `&String` and `&&str` alike once members
  unify as `&str` (the StrArr N27 precedent).
- `expr/array_ops/search.rs`: an await-in-predicate loop iterates owned
  `Value`s, so the predicate parameter is declared `CardJsonOwned` and
  `chain_card_json` emits the real `g(&t, ..)` borrow — the `CardJson` form
  emitted `g(t, ..)` and failed with E0308 at `routes/164` `dismantleTasks`
  (`.some(t => isAuditFailed(t.resp))`). Needs full corpus context, so the
  contract is documentation-verified plus a full znpt regen compile rather
  than a single-file fixture.

## js2rust 0.5.2 (2026-12-05)

> Companion crates unchanged (jsrt 0.1.1, bridge 0.1.2, bridge-macro 0.19.1):
> the publish pipeline skips versions already on crates.io, so only the root
> crate ships. bridge-macro's `js2rust` version constraint follows the root.

### xtranslate survey

- Section header "排除集差异" → **"排除集差分（exclusion diff）"** — restoring the
  historical wording (old-repo doc and the corpus-side `semantic_subset` pin
  both assert 差分). The 0.5.0 flat-repo migration had silently regressed it;
  the mismatch stayed invisible until the vendored corpus regenerated
  `docs/SEMANTIC_SUBSET.md` for the 963 alignment and its sync pin failed.
  Regenerating the doc with this fix restores the pin.

### build_support

- **Translator drift guard (fail-loud).** The build.rs driver now fingerprints
  the vendored translator tree — located through the corpus crate's own
  `js2rust` path dependency — into `.temp/.translator_fingerprint.json`
  (build caches `target/.temp/.git` pruned; watched via rerun-if-changed on
  every pruned-tree file and directory). A `git subtree pull` that changes
  the translator without a codegen in between now FAILS the build with the
  exact `xtranslate codegen` command to run, instead of silently keeping
  stale committed products (the corpus fingerprint never tracked the
  translator, so a pull previously left the gen tree untouched until someone
  remembered to regenerate — the "fix didn't land" illusion). One-time after
  upgrading: a checkout with corpus-fresh products but no translator
  baseline fails once with an "establish the baseline" hint. The manual
  `xtranslate codegen` and the driver's own corpus-drift regeneration both
  re-arm the guard.
- New `build_support::note_codegen_fresh` — shared fingerprint persistence
  for the manual CLI path (corpus + translator hashes, non-panicking).
- `lexical_abs` preserves leading `..` components: the manual
  `xtranslate codegen --config js2rust.toml` runs with a relative base dir,
  and the guard otherwise resolved the vendored tree to a nonexistent path
  and silently disarmed exactly on the codegen road that is supposed to
  re-arm it (live-verified: `.translator_fingerprint.json` stayed untouched
  while the corpus fingerprint refreshed).

## js2rust 0.5.1 / js2rust-jsrt 0.1.1 / js2rust-bridge 0.1.2 / js2rust-bridge-macro 0.19.1 (2026-12-04)

### Toolchain

- **Edition 2024** for every member (root, `jsrt`, `bridge`, `bridge-macro`,
  `xtranslate`).
- **MSRV 1.96** for every member — the floor the parser dependency
  (`oxc 0.149`) declares, so it is also the highest honest "unified" value
  shared with `js2rust-predicate` (1.89 cannot resolve `oxc`).
- New CI `msrv` job at 1.96 (fmt / clippy `-D warnings` / test): the declared
  floor is now executed, not just written down.
- Edition-2024 fallout kept minimal and behaviour-neutral: 8 redundant `ref`
  bindings dropped in `rust_translator/expr/chain.rs`; one genuinely
  collapsible `if` folded (bridge `prelude_native`); the remaining
  `collapsible_if` let-chain nag is silenced at the two crate roots
  (`#![allow(clippy::collapsible_if)]`, documented) so the emission diff
  stays reviewable. `nonminimal_bool` fixes for 1.96's clippy (De Morgan in
  `stmt/core.rs`, an explicit allow on the fixture file
  `tests/local_var_inference.rs`, where `!false` is corpus-shaped on purpose).

### Release plumbing

- New `publish.yml`: tag `v<root version>` publishes in dependency order
  `js2rust-jsrt → js2rust-bridge → js2rust → js2rust-bridge-macro`, skipping
  any version already on crates.io (safe to re-run). The token lives in the
  `cargo` environment, so the job declares `environment: cargo`.

### Verified

- `xtranslate infer --stage b` still byte-identical (md5
  `f29f59d6b662e013666809c7949555bf`); `xtranslate codegen` unchanged (the
  single expected delta in the reference corpus stays the known desensitised
  emission line).
- 428 tests green and clippy `-D warnings` clean on both 1.98.1 and 1.96.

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
