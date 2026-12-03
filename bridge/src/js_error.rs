//! `JsError` (C6 / R32): the error channel for translated functions.
//!
//! Today the emitted channel is bare `String` everywhere (signatures read
//! `Result<T, String>`). This enum is the TARGET model — variants carry
//! WHERE the failure came from, so a caller can distinguish a business
//! rejection from a broken host call without parsing prose:
//!
//! * [`JsError::Message`] — anything that was only ever a string. The
//!   backwards-compat sink: `From<String>` maps here, so a migration to
//!   this type can switch ONE signature family at a time (M3 batches)
//!   while every old `String` error still converts in.
//! * [`JsError::Business`] — the corpus's dominant form: `throw "…"` /
//!   `throw \`…\`` (business rejects hand-written prose). Semantically NOT
//!   a program fault: the order was refused.
//! * [`JsError::Contract`] — a projection/deserialization failure
//!   (`load deserialize failed: …`, a dynamic key reading a shape the
//!   schema does not have). A type contract was violated.
//! * [`JsError::Host`] — the host boundary itself failed (`graphql` /
//!   `golang` transport errors, redis errors).
//!
//! Phase 1 inference only decides whether a call may throw (`throws`
//! marking); it never picks a variant. `throw` sites map to variants by
//! their syntactic shape at emission time: bare string/template/`+`-joined
//! literals → `Business`, `new Error(...)` → `Business` (still prose, with
//! the Error shape kept), `throw e` → pass-through of whatever `e` is,
//! `throw resp.errmsg` → the host field, i.e. `Host`.
//!
//! The shape census over the corpus (line-based, 416 sites):
//! business 382 / rethrow 26 / field 4 / new-Error 4.
//!
//! Migration rule: no signature changes in this batch — gen must stay
//! byte-identical. The emission switch happens per family in M3.

use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JsError {
    /// A bare string error. The compat sink for the current `String`
    /// channel and for any error whose origin the corpus does not reveal.
    Message(String),
    /// A business rejection: `throw "…"`. Not a program fault.
    Business(String),
    /// A projection / deserialization / dynamic-key contract violation.
    Contract(String),
    /// The host boundary failed (transport, storage, external interface).
    Host(String),
}

impl fmt::Display for JsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (tag, msg) = match self {
            JsError::Message(m) => ("", m),
            JsError::Business(m) => ("business", m),
            JsError::Contract(m) => ("contract", m),
            JsError::Host(m) => ("host", m),
        };
        if tag.is_empty() {
            f.write_str(msg)
        } else {
            write!(f, "{tag}: {msg}")
        }
    }
}

impl std::error::Error for JsError {}

impl From<String> for JsError {
    /// Old String-channel errors all land in [`JsError::Message`] — a
    /// migration family can adopt the enum without touching the others.
    fn from(s: String) -> Self {
        JsError::Message(s)
    }
}

impl From<&str> for JsError {
    fn from(s: &str) -> Self {
        JsError::Message(s.to_string())
    }
}

/// The migration bridge in the OTHER direction (S2): a family that has
/// adopted `Result<T, JsError>` is called from a caller still on the old
/// `String` channel through `?` — this conversion keeps the call site
/// template-free (the dispatcher arms stay byte-identical). `Message`
/// renders bare, so round-tripping the compat channel is lossless.
impl From<JsError> for String {
    fn from(e: JsError) -> String {
        e.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string_channel_maps_to_message() {
        assert_eq!(
            JsError::from(String::from("boom")),
            JsError::Message("boom".into())
        );
    }

    /// S2: the reverse bridge — a JsError family called via `?` from a
    /// String-channel caller converts losslessly (Message renders bare).
    #[test]
    fn js_error_converts_back_to_the_string_channel() {
        assert_eq!(String::from(JsError::Message("boom".into())), "boom");
        assert_eq!(
            String::from(JsError::Contract("load failed".into())),
            "contract: load failed"
        );
    }

    #[test]
    fn display_keeps_the_message_channel_clean() {
        // The old channel printed the bare string; Message must not grow a
        // prefix, or every match on the prose inside would break.
        assert_eq!(JsError::Message("boom".into()).to_string(), "boom");
        assert_eq!(
            JsError::Business("boom".into()).to_string(),
            "business: boom"
        );
        assert_eq!(JsError::Contract("c".into()).to_string(), "contract: c");
        assert_eq!(JsError::Host("h".into()).to_string(), "host: h");
    }
}
