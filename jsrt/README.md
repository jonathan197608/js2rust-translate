# js2rust-jsrt

JavaScript builtins (`Date`, `RegExp`, and a handful of small pure helpers)
as plain Rust functions — the runtime layer that js2rust-generated code and
downstream evaluators call.

Design contract:

- **ECMAScript semantics, zero project data.** `Date` and `RegExp` behave
  the same for every project, so they live in one shared crate instead of a
  per-product `Host` trait.
- **No I/O, no globals.** Nothing reads the clock or the environment; the
  time zone is a parameter (`tz_offset_sec` / `wall_tz_sec`). `Date.now()`
  is deliberately absent — callers that want it keep their own reader.
- **No panics** (one documented exception: the JS-named `date` dispatch
  helpers panic on unknown method names, mirroring JS's TypeError). Bad
  input degrades to the lenient result translated expressions rely on:
  `0`, `false`, `None`.

Two `Date.parse` policies live side by side, each pinned by its consumer:

| entry | failure | zone suffix | tone |
|---|---|---|---|
| [`date::parse`] | `0` | ignored (wall-clock UTC model) | lenient — the corpus gate |
| [`date::parse_strict`] | `None` | honoured | strict quickjs/V8 grammar |

Module layout:

- `date` — always compiled, pure integer math, **zero dependencies**
- `misc` (feature) — small serde_json-based builtins
- `regex` (feature) — `RegExp` and the regex-flavoured `String` methods

Take `default-features = false` when you only need `Date`: the dependency
tree stays empty.

Part of the [js2rust-translate] toolchain; re-exported by
[js2rust-bridge] as `jsrt`.

[js2rust-translate]: https://crates.io/crates/js2rust
[js2rust-bridge]: https://crates.io/crates/js2rust-bridge
