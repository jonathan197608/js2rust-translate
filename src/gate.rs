use crate::config::GateConfig;
use crate::js_parser::JsFileInfo;
use serde::Serialize;

/// Result of a single gate rule check.
#[derive(Debug, Clone, Serialize)]
pub struct GateCheckResult {
    pub rule_id: String,
    pub rule_desc: String,
    pub passed: bool,
    pub details: Vec<String>,
}

/// Complete gate check result for one file.
#[derive(Debug, Clone, Serialize)]
pub struct FileGateResult {
    pub file_path: String,
    pub passed: bool,
    pub line_count: usize,
    pub checks: Vec<GateCheckResult>,
    pub failed_rules: Vec<String>,
    pub fail_reason: Option<String>,
}

/// The GateChecker runs gate rules (G0–G8) against a JS file, honouring the
/// per-rule switches from `[gate]` in js2rust.toml.
pub struct GateChecker {
    config: GateConfig,
}

impl Default for GateChecker {
    fn default() -> Self {
        Self::new()
    }
}

impl GateChecker {
    pub fn new() -> Self {
        Self::with_config(GateConfig::default())
    }

    pub fn with_config(config: GateConfig) -> Self {
        GateChecker { config }
    }

    /// Run the enabled gate rules on a single JS file.
    ///
    /// G0 (parse success) is checked first. If G0 fails, all subsequent
    /// rules (G1–G8) are skipped and reported as not-applicable.
    pub fn check_file(&self, info: &JsFileInfo) -> FileGateResult {
        let mut checks = Vec::new();
        let mut failed_rules = Vec::new();

        // ---- G0: oxc parse success ----
        let g0 = self.check_g0_parse_ok(info);
        if !g0.passed {
            failed_rules.push(g0.rule_id.clone());
        }
        checks.push(g0);

        // If G0 failed, skip G1–G8 — the JS source must be fixed first
        if let Some(parse_error) = &info.parse_error {
            return FileGateResult {
                file_path: info.file_path.clone(),
                passed: false,
                line_count: info.line_count,
                checks,
                failed_rules,
                fail_reason: Some(format!("G0: {parse_error}")),
            };
        }

        // ---- G1: fields must be static constants ----
        if self.config.g1_fields_static {
            let g1 = self.check_g1_fields_static(info);
            if !g1.passed {
                failed_rules.push(g1.rule_id.clone());
            }
            checks.push(g1);
        }

        // ---- G2: graphql selection sets must be static ----
        if self.config.g2_graphql_static {
            let g2 = self.check_g2_graphql_static(info);
            if !g2.passed {
                failed_rules.push(g2.rule_id.clone());
            }
            checks.push(g2);
        }

        // ---- G3: property accesses should be covered by types (advisory) ----
        if self.config.g3_property_coverage {
            let g3 = self.check_g3_property_coverage(info);
            if !g3.passed {
                failed_rules.push(g3.rule_id.clone());
            }
            checks.push(g3);
        }

        // ---- G4: no typeof ----
        if self.config.g4_no_typeof {
            let g4 = self.check_g4_no_typeof(info);
            if !g4.passed {
                failed_rules.push(g4.rule_id.clone());
            }
            checks.push(g4);
        }

        // ---- G5: no dynamic property keys ----
        if self.config.g5_no_dynamic_keys {
            let g5 = self.check_g5_no_dynamic_keys(info);
            if !g5.passed {
                failed_rules.push(g5.rule_id.clone());
            }
            checks.push(g5);
        }

        // ---- G6: function signatures have JSDoc ----
        if self.config.g6_jsdoc {
            let g6 = self.check_g6_jsdoc_signatures(info);
            if !g6.passed {
                failed_rules.push(g6.rule_id.clone());
            }
            checks.push(g6);
        }

        // ---- G7: module-level globals must be immutable ----
        if self.config.g7_immutable_globals {
            let g7 = self.check_g7_immutable_globals(info);
            if !g7.passed {
                failed_rules.push(g7.rule_id.clone());
            }
            checks.push(g7);
        }

        // ---- G8: must export at least one function (or implicit entry) ----
        if self.config.g8_must_export {
            let g8 = self.check_g8_must_export(info);
            if !g8.passed {
                failed_rules.push(g8.rule_id.clone());
            }
            checks.push(g8);
        }

        let passed = failed_rules.is_empty();
        let fail_reason = if passed {
            None
        } else {
            Some(format!("Failed: {}", failed_rules.join(", ")))
        };

        FileGateResult {
            file_path: info.file_path.clone(),
            passed,
            line_count: info.line_count,
            checks,
            failed_rules,
            fail_reason,
        }
    }

    // ========================================================================
    // G0: oxc parse success
    // ========================================================================

    fn check_g0_parse_ok(&self, info: &JsFileInfo) -> GateCheckResult {
        match &info.parse_error {
            Some(err) => GateCheckResult {
                rule_id: "G0".to_string(),
                rule_desc: "JS source must parse successfully with oxc".to_string(),
                passed: false,
                details: vec![err.clone()],
            },
            None => GateCheckResult {
                rule_id: "G0".to_string(),
                rule_desc: "JS source must parse successfully with oxc".to_string(),
                passed: true,
                details: vec![],
            },
        }
    }

    // ========================================================================
    // G1: fields used in load() must be static constants
    // ========================================================================

    fn check_g1_fields_static(&self, info: &JsFileInfo) -> GateCheckResult {
        let mut details = Vec::new();

        if info.load_calls.is_empty() {
            return GateCheckResult {
                rule_id: "G1".to_string(),
                rule_desc: "fields used in load() must be static constants".to_string(),
                passed: true,
                details,
            };
        }

        for (line, arg) in &info.load_calls {
            let arg_trimmed = arg.trim();
            if Self::is_identifier(arg_trimmed) {
                if info.fields_declarations.is_empty() {
                    details.push(format!(
                        "Line {}: load() uses variable '{}' but no 'const fields' declaration found in file",
                        line, arg_trimmed
                    ));
                }
            } else if !arg_trimmed.starts_with('`')
                && !arg_trimmed.starts_with('"')
                && !arg_trimmed.starts_with('\'')
            {
                details.push(format!(
                    "Line {}: load() second argument is not a static identifier or literal: '{}'",
                    line, arg_trimmed
                ));
            }
        }

        for (line, content) in &info.fields_declarations {
            if content.is_empty() {
                details.push(format!("Line {}: fields declaration is empty", line));
            }
        }

        GateCheckResult {
            rule_id: "G1".to_string(),
            rule_desc: "fields used in load() must be static constants".to_string(),
            passed: details.is_empty(),
            details,
        }
    }

    // ========================================================================
    // G2: graphql/gql selection sets must be static strings
    // ========================================================================

    fn check_g2_graphql_static(&self, info: &JsFileInfo) -> GateCheckResult {
        let mut details = Vec::new();

        for (line, fn_name, args) in &info.graphql_calls {
            let args_trimmed = args.trim();

            if args_trimmed.starts_with('`') {
                let interpolations = Self::extract_template_interpolations(args_trimmed);
                for interp in &interpolations {
                    let expr = interp.trim();
                    if !Self::is_simple_expression(expr) {
                        details.push(format!(
                            "Line {}: {}() contains dynamic interpolation '{}'",
                            line, fn_name, expr
                        ));
                    }
                }
            } else if !args_trimmed.starts_with('"')
                && !args_trimmed.starts_with('\'')
                && !Self::is_identifier(args_trimmed)
            {
                details.push(format!(
                    "Line {}: {}() argument is not a static string: '{}'",
                    line, fn_name, args_trimmed
                ));
            }
        }

        GateCheckResult {
            rule_id: "G2".to_string(),
            rule_desc: "graphql/gql selection sets must be static strings".to_string(),
            passed: details.is_empty(),
            details,
        }
    }

    // ========================================================================
    // G3: property accesses should be covered by types (advisory)
    // ========================================================================

    fn check_g3_property_coverage(&self, info: &JsFileInfo) -> GateCheckResult {
        let mut details = Vec::new();

        if info.optional_chaining_count > 0 {
            details.push(format!(
                "Advisory: {} optional chaining (?.) accesses found — needs type coverage review",
                info.optional_chaining_count
            ));
        }

        GateCheckResult {
            rule_id: "G3".to_string(),
            rule_desc: "property accesses should be covered by schema types (advisory)".to_string(),
            passed: true,
            details,
        }
    }

    // ========================================================================
    // G4: no typeof
    // ========================================================================

    fn check_g4_no_typeof(&self, info: &JsFileInfo) -> GateCheckResult {
        let mut details = Vec::new();

        for (line, text) in &info.typeof_usages {
            details.push(format!("Line {}: typeof usage found: '{}'", line, text));
        }

        GateCheckResult {
            rule_id: "G4".to_string(),
            rule_desc: "no typeof expressions allowed".to_string(),
            passed: info.typeof_usages.is_empty(),
            details,
        }
    }

    // ========================================================================
    // G5: no dynamic property keys
    // ========================================================================

    fn check_g5_no_dynamic_keys(&self, info: &JsFileInfo) -> GateCheckResult {
        let mut details = Vec::new();

        for (line, text) in &info.dynamic_property_accesses {
            details.push(format!(
                "Line {}: dynamic property access: '{}'",
                line, text
            ));
        }

        GateCheckResult {
            rule_id: "G5".to_string(),
            rule_desc: "no dynamic property keys (obj[variable])".to_string(),
            passed: info.dynamic_property_accesses.is_empty(),
            details,
        }
    }

    // ========================================================================
    // G6: all functions must have JSDoc annotations
    // ========================================================================

    fn check_g6_jsdoc_signatures(&self, info: &JsFileInfo) -> GateCheckResult {
        let mut details = Vec::new();

        for (line, fn_name, has_jsdoc) in &info.function_declarations {
            if !has_jsdoc {
                details.push(format!(
                    "Line {}: function '{}' has no preceding JSDoc comment",
                    line, fn_name
                ));
            }
        }

        GateCheckResult {
            rule_id: "G6".to_string(),
            rule_desc: "all functions must have JSDoc annotations".to_string(),
            passed: details.is_empty(),
            details,
        }
    }

    // ========================================================================
    // G7: module-level globals must be immutable
    // ========================================================================

    fn check_g7_immutable_globals(&self, info: &JsFileInfo) -> GateCheckResult {
        let mut details = Vec::new();

        for (line, kind, name) in &info.top_level_mutable_vars {
            details.push(format!(
                "Line {}: top-level {} '{}' — mutable module-scope variable",
                line, kind, name
            ));
        }

        GateCheckResult {
            rule_id: "G7".to_string(),
            rule_desc: "no cross-function mutable globals (let/var at module scope)".to_string(),
            passed: info.top_level_mutable_vars.is_empty(),
            details,
        }
    }

    // ========================================================================
    // G8: the file must export at least one function, or match an implicit
    //     entry name (e.g. func/ files using `async function main` without
    //     an export statement).
    // ========================================================================

    fn check_g8_must_export(&self, info: &JsFileInfo) -> GateCheckResult {
        let mut details = Vec::new();
        let mut passed = true;

        if !info.has_export {
            let implicit = &self.config.g8_implicit_entry;
            let has_implicit = info
                .function_declarations
                .iter()
                .any(|(_line, name, _has_jsdoc)| implicit.contains(name));
            if !has_implicit {
                passed = false;
                details.push(format!(
                    "No export statement and no top-level fn matching implicit entries {:?}",
                    implicit
                ));
            }
        }

        GateCheckResult {
            rule_id: "G8".to_string(),
            rule_desc: "file must export a function (or match an implicit entry)".to_string(),
            passed,
            details,
        }
    }

    // ========================================================================
    // Helpers
    // ========================================================================

    fn extract_template_interpolations(template: &str) -> Vec<String> {
        let mut result = Vec::new();
        let chars: Vec<char> = template.chars().collect();
        let mut i = 0;
        while i < chars.len() {
            if i + 1 < chars.len() && chars[i] == '$' && chars[i + 1] == '{' {
                let mut depth = 1;
                let start = i + 2;
                let mut end = start;
                while end < chars.len() && depth > 0 {
                    if chars[end] == '{' {
                        depth += 1;
                    } else if chars[end] == '}' {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    end += 1;
                }
                if depth == 0 {
                    let expr: String = chars[start..end].iter().collect();
                    result.push(expr);
                    i = end + 1;
                    continue;
                }
            }
            i += 1;
        }
        result
    }

    fn is_identifier(s: &str) -> bool {
        if s.is_empty() {
            return false;
        }
        let first = s.chars().next().unwrap();
        if !first.is_alphabetic() && first != '_' && first != '$' {
            return false;
        }
        s.chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '$')
    }

    fn is_simple_expression(expr: &str) -> bool {
        let trimmed = expr.trim();
        if Self::is_identifier(trimmed) {
            return true;
        }
        let parts: Vec<&str> = trimmed.split('.').collect();
        if parts.iter().all(|p| Self::is_identifier(p.trim())) && parts.len() >= 2 {
            return true;
        }
        false
    }
}
