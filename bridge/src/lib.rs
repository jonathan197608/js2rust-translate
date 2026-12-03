//! js2rust-bridge — the **runtime** half of the js2rust toolchain.
//!
//! Dependency architecture (one-way, no cycles):
//!
//! ```text
//!   js2rust-bridge-macro ──(compile time)──> js2rust ──> js2rust-bridge
//!        (proc macros)                    (translator)   (this crate)
//! ```
//!
//! Downstream crates that only *run* translated code depend on this crate
//! (light: `serde_json` + `regex`). They pull `js2rust` itself only when they
//! run offline codegen, and `js2rust-bridge-macro` only when they use the
//! single-file `#[func]` / `#[route]` / `bridge!` macros.
//!
//! # What this crate is for
//!
//! The static Rust tier translates whole functions and calls **Rust** fns at
//! run time. Every script translation/evaluation tier is retired, so the crate
//! now provides only the run-time support surface the generated Rust calls.
//!
//! Contents:
//!
//! - [`host_bridge`] — the Host ABI value boundary: a `serde_json::Value`
//!   narrowed to the static Rust type a local was declared with.
//! - [`prelude_native`] — the four JS global string codecs
//!   (`encodeURIComponent` / `decodeURIComponent` / `escape` / `unescape`) as
//!   plain Rust fns the generated code calls directly.
//! - [`jsrt`] — the [`js2rust-jsrt`] crate, re-exported: the JavaScript
//!   builtins (`Date`, `RegExp`) the translator lowers to. Pure functions,
//!   no I/O, time zone passed in: project-free by design. Generated
//!   `js2rust_bridge::jsrt::<path>` paths are unchanged by the re-export.
//! - [`harness`] — big-stack thread scaffolding for tests and embedders.
//! - [`host_registry`] — built-in jsrt host-fn rows.
//!
//! [`js2rust-jsrt`]: https://docs.rs/js2rust-jsrt
//!
//! # Retired
//!
//! The script **function tier** — whole-file units, helper carriers, the
//! `fn -> module` symbol table, the per-request `__global_init_*` seeds, the
//! cross-tier channel that used to sit behind `run_fn_dyn`, and the v1
//! per-call interpreter runtime (the process-wide AST cache, the host bridge
//! object, `host_reg!`) — is **deleted**. The script **expression tier**
//! (engine, `expr_runtime`, `host_reg_tag!`, the shared expression runtime,
//! the prelude assembly) followed it in 2026-10, and the `Dynamic` value type
//! went with it in favour of `serde_json::Value`. Nothing in this crate
//! evaluates a script any more.

pub mod harness;
pub mod host_bridge;
pub mod host_registry;
pub mod js_error;
pub mod prelude_native;

/// The JavaScript builtins crate, re-exported so generated code's
/// `js2rust_bridge::jsrt::<path>` links against exactly one implementation.
pub use js2rust_jsrt as jsrt;

pub use js_error::JsError;
