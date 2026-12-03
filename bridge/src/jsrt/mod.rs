//! `jsrt` — the JavaScript builtins the translator lowers *to*.
//!
//! Everything here is **ECMAScript semantics, not corpus data**: `Date` and
//! `RegExp` behave the same for every project. That is why these live in the
//! bridge crate (shared by both tiers) instead of in a `Host` trait the
//! consumer has to implement per product.
//!
//! Two rules keep this layer corpus-free:
//!
//! 1. **No I/O, no globals.** Nothing reads the clock, the environment or a
//!    process-wide default. Where a value is policy (the time zone), it is a
//!    parameter (`tz_offset_sec`) supplied by the caller — the translator
//!    takes it from `[[host.native_functions]]` in the project's config.
//! 2. **No panics.** Bad input (an unparsable date, an invalid regex) yields
//!    the same *lenient* result the JS corpus relies on — `0`, `false`,
//!    `None` — never an `Err` the caller has to thread through an expression.

pub mod date;
pub mod misc;
pub mod regex;
