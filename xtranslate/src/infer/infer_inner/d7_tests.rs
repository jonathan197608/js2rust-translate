//! P3-3c-2 (contactDate): the D7 marker and the projection Approx guards.
//!
//! The defect (4 files, the whole evidence_incomplete class): a
//! getFormattedDate-shaped helper was marked D7 because its Date-method
//! locals (`now.getFullYear()`) fell through the builtin table as opaque
//! host calls, and the D7 arm then smeared the CALLER FILE's order
//! projection over every field the helper fed
//! (`params.contactDate <- Obj(<the whole Route>)`).
//!
//! Two guards: the Date/Number/String primitive method families never
//! introduce an opaque value (dynamic.rs), and the projection Approx is a
//! CROSS-FILE privilege — a same-file local has no per-caller-query
//! contract, so it stays bottom (call.rs).

use super::*;

fn mk_fn(
    unique: &str,
    module: &str,
    js: &str,
    rel: &str,
    is_entry: bool,
) -> js2rust::symbol_table::FnSymbol {
    js2rust::symbol_table::FnSymbol {
        unique_name: unique.into(),
        module: module.into(),
        js_name: js.into(),
        rel_path: rel.into(),
        is_export: true,
        is_async: true,
        is_entry,
        callees: vec![],
        callee_fns: vec![],
        writes: vec![],
        writes_globals: false,
    }
}

fn file_entry(
    rel: &str,
    module: &str,
    dir: &str,
    stem: &str,
    imports: Vec<js2rust::symbol_table::ImportBinding>,
    fns: Vec<usize>,
) -> js2rust::symbol_table::FileEntry {
    js2rust::symbol_table::FileEntry {
        rel_path: rel.into(),
        module: module.into(),
        dir: dir.into(),
        stem: stem.into(),
        imports,
        fn_indices: fns,
        const_indices: vec![],
        class_indices: vec![],
    }
}

/// One small corpus: routes/r.js has `route` (the entry) and the file-tail
/// helper `getFormattedDate` (the getFormattedDate shape: Date methods into
/// a template return). js/async.js hosts golang.
fn corpus(src: &str) -> (js2rust::symbol_table::SymbolTable, Vec<CorpusFile>) {
    let mut st = js2rust::symbol_table::SymbolTable::default();
    st.naming.insert("js/async.js".into(), "js_async".into());
    st.naming.insert("routes/r.js".into(), "routes_r".into());
    st.fns.push(mk_fn(
        "js_async_golang",
        "js_async",
        "golang",
        "js/async.js",
        false,
    ));
    st.fns.push(mk_fn(
        "routes_r_route",
        "routes_r",
        "route",
        "routes/r.js",
        true,
    ));
    st.fns.push(mk_fn(
        "routes_r_get_formatted_date",
        "routes_r",
        "getFormattedDate",
        "routes/r.js",
        false,
    ));
    st.files.push(file_entry(
        "js/async.js",
        "js_async",
        "js",
        "async.js",
        vec![],
        vec![0],
    ));
    st.files.push(file_entry(
        "routes/r.js",
        "routes_r",
        "routes",
        "r.js",
        vec![js2rust::symbol_table::ImportBinding {
            local_name: "golang".into(),
            imported_name: "golang".into(),
            source_module: "AsyncPub".into(),
            source_file: Some("js/async.js".into()),
        }],
        vec![1, 2],
    ));
    let files = vec![
        CorpusFile {
            rel: "js/async.js".into(),
            src: "export async function golang(name, data) {\n                     const resp = await graphql(name);\n                     return resp.golang;\n                     }\n".into(),
        },
        CorpusFile {
            rel: "routes/r.js".into(),
            src: src.into(),
        },
    ];
    (st, files)
}

/// The Date family does not make the helper dynamic — its template return
/// stays a SCALAR ret that flows to callers, never a D7 projection Approx.
#[test]
fn date_family_does_not_mark_the_helper_dynamic() {
    let route_src = "import {golang} from 'AsyncPub';\n\
                     export async function route(code) {\n\
                     const params = { contactDate: getFormattedDate(), n: 1 };\n\
                     await golang('eop.x', params);\n\
                     return getFormattedDate().length;\n\
                     }\n\
                     function getFormattedDate() {\n\
                     const now = new Date();\n\
                     const year = now.getFullYear();\n\
                     const month = String(now.getMonth() + 1).padStart(2, '0');\n\
                     return year + month;\n\
                     }\n";
    let (st, files) = corpus(route_src);

    let bounds = crate::infer::dynamic::mark(&st, &files);
    assert!(
        !bounds.fns.contains("routes_r_get_formatted_date"),
        "the Date-family helper must not become a D7 boundary: {:?}",
        bounds.fns
    );

    // End to end: params.contactDate carries STRING evidence (the helper's
    // ret flows in), never the file's RouteR projection.
    let mut proj: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    proj.insert(
        "RouteR".to_string(),
        vec![("status".to_string(), "Option<Obj(S_status)>".to_string())],
    );
    let res = crate::infer::engine::infer(
        &st,
        &files,
        &bounds.fns,
        &crate::infer::engine::WireForwarders::default(),
        &proj,
        None,
    );
    let cd = res
        .slots
        .iter()
        .find(|s| s.owner == "routes_r_route" && s.name == "params.contactDate");
    let Some(cd) = cd else {
        panic!(
            "params.contactDate slot missing: {:?}",
            res.slots.iter().map(|s| &s.name).collect::<Vec<_>>()
        );
    };
    assert!(
        !cd.evidence
            .iter()
            .any(|e| matches!(e, Ty::Obj(n) if n == "RouteR")),
        "the file projection leaked onto params.contactDate: {:?}",
        cd.evidence
    );
    // The helper's ret is a String ret: routing through the flow graph,
    // the string must reach the field through param classes or stay bottom
    // for the weak default — both fine. The ONLY forbidden answer is Obj.
    assert!(
        cd.evidence.iter().all(|e| !matches!(e, Ty::Obj(_))),
        "no Obj evidence may sit on contactDate: {:?}",
        cd.evidence
    );
}

/// The same-file guard: a SAME-FILE helper that IS a genuine D7 boundary
/// (an unresolved host call in its return) must not lend the caller file's
/// order projection at its call sites — the Approx models the cross-file
/// load/golang family, whose answer follows the caller's own query.
#[test]
fn same_file_d7_never_lends_the_file_projection() {
    let route_src = "import {golang} from 'AsyncPub';\n\
                     export async function route(code) {\n\
                     const stamp = sameFileOpaque();\n\
                     const params = { stamp: stamp, note: 'x' };\n\
                     await golang('eop.x', params);\n\
                     return null;\n\
                     }\n\
                     async function sameFileOpaque() {\n\
                     return uuid();\n\
                     }\n";
    let (mut st, files) = corpus(route_src);
    // sameFileOpaque replaces getFormattedDate in the symbol table entry.
    st.fns.pop(); // the synthetic getFormattedDate
    st.fns.push(mk_fn(
        "routes_r_same_file_opaque",
        "routes_r",
        "sameFileOpaque",
        "routes/r.js",
        false,
    ));
    let route_src_fix = route_src;
    let files: Vec<CorpusFile> = files
        .into_iter()
        .map(|f| {
            if f.rel == "routes/r.js" {
                CorpusFile {
                    rel: f.rel,
                    src: route_src_fix.into(),
                }
            } else {
                f
            }
        })
        .collect();

    let bounds = crate::infer::dynamic::mark(&st, &files);
    assert!(
        bounds.fns.contains("routes_r_same_file_opaque"),
        "the same-file helper IS a genuine boundary (return uuid()): {:?}",
        bounds.fns
    );

    let mut proj: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    proj.insert(
        "RouteR".to_string(),
        vec![("status".to_string(), "Option<Obj(S_status)>".to_string())],
    );
    let res = crate::infer::engine::infer(
        &st,
        &files,
        &bounds.fns,
        &crate::infer::engine::WireForwarders::default(),
        &proj,
        None,
    );
    // Every params.* slot of the entry must be free of the RouteR
    // projection — the call site's value came from a same-file helper.
    for s in res
        .slots
        .iter()
        .filter(|s| s.owner == "routes_r_route" && s.name.starts_with("params."))
    {
        assert!(
            !s.evidence
                .iter()
                .any(|e| matches!(e, Ty::Obj(n) if n == "RouteR")),
            "a same-file D7 helper lent RouteS/RouteR at its call site: {} {:?}",
            s.name,
            s.evidence
        );
    }
}
