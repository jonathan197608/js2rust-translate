# js2rust-bridge

Runtime bridge for code translated by [js2rust](../js2rust): the JSON value
boundary and the four JS global string codecs, plus a re-export of the
[js2rust-jsrt](../jsrt) builtins the translator lowers to.

This crate is intentionally light (`serde_json` + the jsrt crate only).
Downstream crates that only **run** translated code depend on this crate;
the heavy translator (`oxc`/`syn`/`quote`) lives in `js2rust` and is needed
only for offline codegen.

- `host_bridge` — `json_to_js_*`: a `serde_json::Value` narrowed to the static
  Rust type a local was declared with (JS coercion rules)
- `prelude_native` — `encodeURIComponent` / `decodeURIComponent` / `escape` /
  `unescape` as plain Rust fns
- `jsrt` — the [js2rust-jsrt](https://crates.io/crates/js2rust-jsrt) crate,
  re-exported (JavaScript builtins: `Date`, `RegExp`, …; pure, no I/O), so
  generated `js2rust_bridge::jsrt::<path>` paths are unchanged
- `harness` — big-stack thread scaffolding for tests and embedders
- `host_registry` — built-in jsrt host-fn rows

License: MIT
