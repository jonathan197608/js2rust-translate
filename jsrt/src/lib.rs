//! `js2rust-jsrt` — the JavaScript builtins the js2rust toolchain lowers *to*.
//!
//! Everything here is **ECMAScript semantics, not project data**: `Date` and
//! `RegExp` behave the same for every project. [`js2rust-bridge`] re-exports
//! this crate as `jsrt` so generated code (`js2rust_bridge::jsrt::<path>`)
//! keeps its paths, and evaluators that only need `Date`
//! (`js2rust-predicate`) depend on the date module alone with
//! `default-features = false` — pure integer math, zero dependencies.
//!
//! Two rules keep this layer project-free:
//!
//! 1. **No I/O, no globals.** Nothing reads the clock, the environment or a
//!    process-wide default. Where a value is policy (the time zone), it is a
//!    parameter (`tz_offset_sec`) supplied by the caller. `Date.now()` is
//!    therefore *not* here — the caller that wants the wall clock keeps its
//!    own one-line reader.
//! 2. **No panics.** Bad input (an unparsable date, an invalid regex) yields
//!    the same *lenient* result translated code relies on — `0`, `false`,
//!    `None` — never an `Err` the caller has to thread through an expression.
//!
//! Exception: the JS-named dispatch helpers ([`date::component_get`] /
//! [`date::component_set`]) panic on an unknown method name, mirroring the
//! TypeError JS throws; no translated call site reaches one.
//!
//! Features: `date` is unconditional; `misc` (serde_json-based small
//! builtins) and `regex` (the regex-flavoured `String` methods) are cargo
//! features, on by default.
//!
//! [`js2rust-bridge`]: https://crates.io/crates/js2rust-bridge

pub mod date;
#[cfg(feature = "misc")]
pub mod misc;
#[cfg(feature = "regex")]
pub mod regex;
