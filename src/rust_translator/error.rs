//! TranslateError — the failure taxonomy for the JS→Rust route translator.
//!
//! Every failure category maps to the same integration behaviour: the route
//! falls back to rquickjs (stub handler remains), and the reason is recorded
//! in the translate report. No failure ever blocks other routes.

/// Why a route file could not be (fully) translated.
#[derive(Debug, Clone)]
pub enum TranslateError {
    /// oxc could not parse the file (should be impossible for gate-passing files — G0).
    ParseFailed(String),
    /// The route function could not be found in the program.
    NoRouteFunction(String),
    /// A syntax construct that is valid JS but outside the current translator scope.
    /// `feature` names the construct (used for coverage stats in the report),
    /// `detail` locates it (line + source snippet).
    Unsupported { feature: String, detail: String },
    /// A known host/library function is not yet mapped in the translator.
    UnknownCall { callee: String, detail: String },
    /// Type-level mismatch: e.g. accessing a member on a non-projection variable
    /// in a way the static translator cannot verify.
    TypeConflict { detail: String },
}

impl TranslateError {
    pub fn unsupported(feature: impl Into<String>, detail: impl Into<String>) -> Self {
        // P10: an unnamed construct is a translation failure — the event goes
        // on the uncovered list as well as the per-fn tier tag.
        let feature = feature.into();
        crate::rule_hits::record_uncovered("unsupported_syntax", &feature);
        TranslateError::Unsupported {
            feature,
            detail: detail.into(),
        }
    }

    pub fn unknown_call(callee: impl Into<String>, detail: impl Into<String>) -> Self {
        let callee = callee.into();
        crate::rule_hits::record_uncovered("unknown_call", &callee);
        TranslateError::UnknownCall {
            callee,
            detail: detail.into(),
        }
    }

    /// Short machine-readable category for report aggregation.
    pub fn category(&self) -> &'static str {
        match self {
            TranslateError::ParseFailed(_) => "parse_failed",
            TranslateError::NoRouteFunction(_) => "no_route_function",
            TranslateError::Unsupported { .. } => "unsupported_syntax",
            TranslateError::UnknownCall { .. } => "unknown_call",
            TranslateError::TypeConflict { .. } => "type_conflict",
        }
    }

    /// Feature name for coverage aggregation (only meaningful for Unsupported/UnknownCall).
    pub fn feature_name(&self) -> &str {
        match self {
            TranslateError::Unsupported { feature, .. } => feature,
            TranslateError::UnknownCall { callee, .. } => callee,
            _ => self.category(),
        }
    }
}

impl std::fmt::Display for TranslateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TranslateError::ParseFailed(m) => write!(f, "parse failed: {}", m),
            TranslateError::NoRouteFunction(p) => write!(f, "no route function in {}", p),
            TranslateError::Unsupported { feature, detail } => {
                write!(f, "unsupported syntax [{}]: {}", feature, detail)
            }
            TranslateError::UnknownCall { callee, detail } => {
                write!(f, "unknown call [{}]: {}", callee, detail)
            }
            TranslateError::TypeConflict { detail } => write!(f, "type conflict: {}", detail),
        }
    }
}

impl std::error::Error for TranslateError {}
