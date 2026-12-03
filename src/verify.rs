//! verify.rs — structural verification of generated output.
//!
//! Checks that a codegen product directory (`src/gen/`) is internally
//! consistent BEFORE semantic tests run:
//!
//! - the four generated files exist (gen.rs / types.rs / dispatch.rs /
//!   manifest.json)
//! - dispatch.rs imports `super::Route` (not the stale `super::gen::Route`)
//! - gen.rs declares the expected submodules and keeps `async_trait` +
//!   `run_route_by_name`
//! - types.rs carries a plausible struct count
//! - dispatch.rs carries a plausible route count
//! - manifest.json follows the bridge! contract (schema v1) and EVERY
//!   declared handler is re-exported by gen.rs
//!
//! Generic over projects: pass any generated output directory.

use std::path::Path;

/// Summary of one successful structural verification pass.
#[derive(Debug, Clone)]
pub struct GenReport {
    /// gen.rs size in bytes.
    pub gen_bytes: u64,
    /// types.rs size in bytes.
    pub types_bytes: u64,
    /// dispatch.rs size in bytes.
    pub dispatch_bytes: u64,
    /// `pub struct` count in types.rs.
    pub types_structs: usize,
    /// Approximate route name count in dispatch.rs (string-literal estimate).
    pub dispatch_routes: usize,
    /// Handlers re-exported by gen.rs (`pub use func::` + `pub use routes::`).
    pub gen_handlers: usize,
    /// Handlers declared in manifest.json.
    pub manifest_handlers: usize,
    /// manifest.json schema version (must be 1 for the bridge! contract).
    pub manifest_version: i64,
}

impl std::fmt::Display for GenReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let kb = |b: u64| b as f64 / 1024.0;
        writeln!(f, "  gen.rs:      {:.1} KB", kb(self.gen_bytes))?;
        writeln!(
            f,
            "  types.rs:    {:.1} KB, {} structs",
            kb(self.types_bytes),
            self.types_structs
        )?;
        writeln!(
            f,
            "  dispatch.rs: {:.1} KB, ~{} routes",
            kb(self.dispatch_bytes),
            self.dispatch_routes
        )?;
        writeln!(f, "  handlers:    {}", self.gen_handlers)?;
        writeln!(
            f,
            "  manifest:    {} handlers, schema v{} (bridge! contract)",
            self.manifest_handlers, self.manifest_version
        )
    }
}

/// Run all structural checks over `<gen_dir>` (a codegen output directory
/// containing gen.rs, types.rs, dispatch.rs, manifest.json).
///
/// Returns the summary report, or the first failed check as `Err`.
pub fn verify_generated_output(gen_dir: &Path) -> Result<GenReport, String> {
    let read = |name: &str| -> Result<String, String> {
        std::fs::read_to_string(gen_dir.join(name))
            .map_err(|e| format!("Failed to read {name}: {e}"))
    };

    let gen_rs = read("gen.rs")?;
    let types_rs = read("types.rs")?;
    let dispatch_rs = read("dispatch.rs")?;

    // dispatch.rs must import the crate-level Route, not the stale
    // `super::gen::Route` path. The dispatch table itself names nothing but
    // fn/static items, so NO Route import is correct — a top-level one was
    // rustc unused_imports on the generated output.
    if dispatch_rs.contains("use super::gen::Route") {
        return Err(
            "dispatch.rs still contains `use super::gen::Route` — should be `use super::Route`"
                .into(),
        );
    }
    if dispatch_rs.contains("use super::Route") {
        return Err("dispatch.rs contains an unused `use super::Route` — remove the import".into());
    }

    // gen.rs: module declarations + async_trait + dispatcher.
    if !gen_rs.contains("pub mod types;") || !gen_rs.contains("pub mod dispatch;") {
        return Err("gen.rs missing module declarations".into());
    }
    if !gen_rs.contains("#[async_trait::async_trait]") {
        return Err("gen.rs missing async_trait attribute".into());
    }
    if !gen_rs.contains("pub async fn run_route_by_name") {
        return Err("gen.rs missing run_route_by_name".into());
    }

    // types.rs: plausible struct count.
    let types_structs = types_rs.matches("pub struct ").count();
    if types_structs < 100 {
        return Err(format!(
            "types.rs has only {types_structs} structs — expected 300+"
        ));
    }

    // dispatch.rs: plausible route count.
    let dispatch_routes = dispatch_rs.matches('"').count() / 2; // rough estimate
    if dispatch_routes < 100 {
        return Err(format!(
            "dispatch.rs has too few routes ({dispatch_routes})"
        ));
    }

    // bridge! contract (P-A2): manifest.json schema + every declared handler
    // must be re-exported by gen.rs.
    let manifest_json = read("manifest.json")?;
    let manifest: serde_json::Value = serde_json::from_str(&manifest_json)
        .map_err(|e| format!("Failed to parse manifest.json: {e}"))?;
    let version = manifest["version"]
        .as_i64()
        .ok_or("manifest.json missing `version`")?;
    if version != 1 {
        return Err(format!(
            "manifest.json schema version {version} != 1 (bridge! contract mismatch)"
        ));
    }
    let handlers = manifest["handlers"]
        .as_array()
        .ok_or("manifest.json missing `handlers`")?;
    if handlers.len() < 100 {
        return Err(format!(
            "manifest.json has only {} handlers — expected 300+",
            handlers.len()
        ));
    }
    for h in handlers {
        let name = h["handler"]
            .as_str()
            .ok_or("manifest handler entry missing `handler`")?;
        if !gen_rs.contains(&format!("pub use func::{name};"))
            && !gen_rs.contains(&format!("pub use routes::{name};"))
        {
            return Err(format!(
                "manifest handler `{name}` is not re-exported by gen.rs"
            ));
        }
    }

    let gen_handlers =
        gen_rs.matches("pub use func::").count() + gen_rs.matches("pub use routes::").count();

    Ok(GenReport {
        gen_bytes: gen_rs.len() as u64,
        types_bytes: types_rs.len() as u64,
        dispatch_bytes: dispatch_rs.len() as u64,
        types_structs,
        dispatch_routes,
        gen_handlers,
        manifest_handlers: handlers.len(),
        manifest_version: version,
    })
}
