// Per-file metadata and route-name/param extraction (PassingFile and the three pub helpers). Moved verbatim from pipeline.rs.

use std::path::Path;

use crate::js_parser::JsFileInfo;

// ============================================================================
// PassingFile — metadata for each gate-passing file
// ============================================================================

#[derive(Clone)]
pub struct PassingFile {
    /// Relative path from data/, e.g. "routes/104.js"
    pub rel_path: String,
    /// Route name (file name without .js), e.g. "104", "放弃处理"
    pub route_name: String,
    /// Sanitized Rust struct name, e.g. "Route104"
    pub struct_name: String,
    /// Whether this file has `const fields` declarations
    pub has_fields: bool,
    /// Extra parameters from JSDoc (e.g. "{route, operator, operator_name, role, role_detail, remarks}")
    pub extra_params: Option<String>,
    /// Entry fn name `{module}_{js_entry_fn}` (decision 5, no `handler_`
    /// prefix). Key for translated_bodies and every dispatch/manifest
    /// reference to this file's handler.
    pub entry_fn_name: String,
}

/// Extract the route name from a file path.
/// "routes/104.js" → "104", "routes/放弃处理.js" → "放弃处理"
pub fn extract_route_name(rel_path: &str) -> String {
    Path::new(rel_path)
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// Count the JS entry function's parameters (1 for `route(code)` / `main(req)`,
/// 2 for `route(code, extra)`). Used to pick the route handler's arity.
pub fn count_route_params(source: &str) -> usize {
    for line in source.lines() {
        let t = line.trim();
        let Some(open) = t.find('(') else { continue };
        let Some(close) = t.find(')') else { continue };
        if open >= close {
            continue;
        }
        let head = &t[..open];
        if !(head.contains("function route") || head.contains("function main")) {
            continue;
        }
        let inner = &t[open + 1..close];
        let params = inner
            .split(',')
            .map(|p| p.trim())
            .filter(|p| !p.is_empty())
            .count();
        return if params == 0 { 1 } else { params };
    }
    2 // default: route(code, extra)
}

/// Extract the extra parameter destructuring from the route function's JSDoc.
pub fn extract_extra_params(info: &JsFileInfo) -> Option<String> {
    let mut params = Vec::new();
    for line in &info.lines {
        let trimmed = line.trim();
        if trimmed.starts_with("* @param") || trimmed.starts_with(" * @param") {
            let after_param = if let Some(idx) = trimmed.find("@param") {
                &trimmed[idx + 6..]
            } else {
                continue;
            };
            let after_type = if after_param.trim().starts_with('{') {
                if let Some(end) = after_param.find('}') {
                    &after_param[end + 1..]
                } else {
                    after_param
                }
            } else {
                after_param
            };
            let name = after_type.split_whitespace().next().unwrap_or("");
            if !name.is_empty() && name != "code" {
                params.push(name.to_string());
            }
        }
    }
    if params.is_empty() {
        None
    } else {
        Some(params.join(", "))
    }
}
