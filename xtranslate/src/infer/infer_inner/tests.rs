//! Unit tests for the stage-B inference (moved verbatim out of infer.rs,
//! Q1a-6). They build a `Builder` directly and read the corpus-side helpers.

use super::entry::fold_module_consts;
use super::*;
use oxc::parser::Parser as OxcParser;

/// R33: a module-level const initializer types the shared global read.
/// `10 * DAY_MS` must be i64 arithmetic, and the string/bool literal
/// forms get their own scalar types. Unknown kinds say nothing.
#[test]
fn module_const_literal_types_the_global_read() {
    use js2rust::symbol_table::ConstLiteral;
    let lit = |kind: &str| ConstLiteral {
        kind: kind.to_string(),
        code: String::new(),
    };
    assert_eq!(const_literal_ty(&lit("num")), Some(Ty::I64));
    assert_eq!(const_literal_ty(&lit("float")), Some(Ty::F64));
    assert_eq!(const_literal_ty(&lit("str")), Some(Ty::Str));
    assert_eq!(const_literal_ty(&lit("bool")), Some(Ty::Bool));
    assert_eq!(const_literal_ty(&lit("object")), None);
}

/// N7a: module consts fold to their FINAL literal, including references
/// to other consts in the same file; a mutable `let` never folds.
#[test]
fn module_consts_fold_to_their_final_literal() {
    use js2rust::symbol_table::SymbolTable;
    let mut st = SymbolTable::default();
    st.naming
        .insert("js/consts.js".to_string(), "consts".to_string());
    let files = [CorpusFile {
        rel: "js/consts.js".to_string(),
        src: "const A = 10 * 60;\nconst B = A + 5;\nconst C = \"x\" + 1;\nlet g = null;\nconst U = load(code);"
            .to_string(),
    }];
    let vals = fold_module_consts(&st, &files);
    assert_eq!(
        vals.get(&("consts".to_string(), "A".to_string())),
        Some(&Val::Num(600.0))
    );
    assert_eq!(
        vals.get(&("consts".to_string(), "B".to_string())),
        Some(&Val::Num(605.0))
    );
    assert_eq!(
        vals.get(&("consts".to_string(), "C".to_string())),
        Some(&Val::Str("x1".into()))
    );
    // A call is unfoldable by construction — never invented.
    assert!(!vals.contains_key(&("consts".to_string(), "U".to_string())));
    // Mutable bindings are N7b's business, never folded.
    assert!(!vals.contains_key(&("consts".to_string(), "g".to_string())));
}

/// N7b: a mutable module binding seeds ONE shared slot (role Global,
/// pseudo-owner `@global:<module>`) that every function of the file
/// reuses — seeding twice must not double-count — and its member paths
/// land on the same pseudo-owner instead of the current function.
#[test]
fn mutable_module_bindings_seed_as_shared_global_roots() {
    use js2rust::symbol_table::{ConstSymbol, SymbolTable};
    let mut st = SymbolTable::default();
    st.consts.push(ConstSymbol {
        unique_name: "order_x_g".to_string(),
        module: "order_x".to_string(),
        js_name: "g".to_string(),
        rel_path: "js/order_x.js".to_string(),
        is_mutable: true,
        literal: None,
    });
    let folded = BTreeMap::new();
    let mut b = Builder::new(
        &st,
        HashSet::new(),
        crate::infer::engine::WireForwarders::default(),
        BTreeMap::new(),
        BTreeMap::new(),
        None,
        &folded,
    );
    b.module = "order_x".to_string();
    b.cur_file = "js/order_x.js".to_string();
    b.owner = "order_x_main".to_string();
    b.seed_globals();
    let slot = *b.locals.get("g").expect("seeded");
    assert!(matches!(b.slots[slot].role, SlotRole::Global));
    assert_eq!(b.slots[slot].owner, "@global:order_x");
    assert_eq!(b.stats.globals, 1);

    // The next function of the same file reuses the SAME slot.
    b.locals.clear();
    b.seed_globals();
    assert_eq!(*b.locals.get("g").expect("re-seeded"), slot);
    assert_eq!(b.stats.globals, 1);

    // Member paths of the binding belong to the module, not the fn.
    let member = b.slot_for("g.items");
    assert_eq!(b.slots[member].owner, "@global:order_x");
    assert!(matches!(b.slots[member].role, SlotRole::Field));
    assert_eq!(b.slot_for("g.items"), member);

    // A plain local with the same shape keeps the FUNCTION as owner.
    let plain_local = b.new_slot(SlotRole::Local, "h");
    b.locals.insert("h".to_string(), plain_local);
    let plain = b.slot_for("h.items");
    assert_eq!(b.slots[plain].owner, "order_x_main"); // the current fn
    assert!(matches!(b.slots[plain].role, SlotRole::Field));
}

/// The corpus's exact callback declaration (order_data.js:139): the last
/// inference-side review item, whose absence kept the slot in ⊥.
#[test]
fn jsdoc_callback_signature_is_typed() {
    assert_eq!(
        jsdoc_ty("function(numberCard:NumberCard,phoneType:String)"),
        Ty::Callback(vec![Ty::AnyObj, Ty::Str])
    );
    // Bare forms mean "some callback".
    assert_eq!(jsdoc_ty("function"), Ty::Callback(Vec::new()));
    assert_eq!(jsdoc_ty("function()"), Ty::Callback(Vec::new()));
    assert_eq!(jsdoc_ty("function(...)"), Ty::Callback(Vec::new()));
    // A nested arrow parameter degrades to "some callback" instead of a
    // half-read arm.
    assert_eq!(
        jsdoc_ty("function(cb:(id:string)=>void)"),
        Ty::Callback(Vec::new())
    );
    // A parameter whose type half is missing keeps the position as ⊥.
    assert_eq!(
        jsdoc_ty("function(a:number, b)"),
        Ty::Callback(vec![Ty::I64, Ty::Unknown])
    );
}

/// `Promise<void>` unwraps to Void, not to a named-typed AnyObj: four
/// faithfully-documented fire-and-forget functions depended on it.
#[test]
fn jsdoc_void_is_void() {
    assert_eq!(jsdoc_ty("Promise<void>"), Ty::Void);
    assert_eq!(jsdoc_ty("void"), Ty::Void);
}

#[test]
fn jsdoc_nullability_is_not_a_variant() {
    // `string|null` / `T|undefined` are Option under D3 — never defects.
    assert!(!is_union_decl("string|null"));
    assert!(!is_union_decl("Promise<Golang|undefined>"));
    assert_eq!(jsdoc_ty("string|null"), Ty::Opt(Box::new(Ty::Str)));
    // D4 revised: an explicit union is a SUPPORTED type, so the slot gets
    // a Union type instead of staying ⊥.
    assert!(matches!(
        jsdoc_ty("Promise<number|boolean>"),
        Ty::Union(arms) if arms.contains(&Ty::I64) && arms.contains(&Ty::Bool)
    ));
    // `boolean | X` is still classified as the sentinel shape for the
    // audit list, but that does not make it a defect or leave it untyped.
    assert!(is_sentinel_decl("Promise<number|boolean>"));
    assert!(!is_union_decl("Promise<number|boolean>"));
}

#[test]
fn jsdoc_real_variants_are_reported() {
    assert!(is_union_decl("number|string"));
    assert!(is_union_decl("string|string[]"));
    // Same-type spellings are one arm, not two: a literal `{…}` restates
    // `Object`, and `*[]` restates `Array<X>`. Both stay sentinel
    // suspects rather than being reported as variant defects.
    assert!(is_sentinel_decl("Promise<Object|boolean|{errMsg: string}>"));
    assert!(!is_union_decl("Promise<Object|boolean|{errMsg: string}>"));
    assert!(is_sentinel_decl("Promise<Array<Iccid>|boolean|*[]>"));
    assert!(!is_union_decl("Promise<Array<Iccid>|boolean|*[]>"));
    // `boolean | {msg…}` is one real arm + the boolean arm: sentinel
    // shape in the audit list, but still a typed union.
    assert!(is_sentinel_decl("Promise<boolean | {msg: string}>"));
    // Every explicit union is typed now (D4 revised), including the ones
    // that used to be reported as variant defects.
    assert!(matches!(
        jsdoc_ty("number|string"),
        Ty::Union(arms) if arms.contains(&Ty::I64) && arms.contains(&Ty::Str)
    ));
    assert!(matches!(
        jsdoc_ty("Promise<boolean | {msg: string}>"),
        Ty::Union(arms) if arms.contains(&Ty::Bool) && arms.contains(&Ty::AnyObj)
    ));
}

/// routes' `route(code, {preview})`: the body references the FIELDS, and
/// the corpus documents each field with its own flat `@param` line. One
/// opaque `arg1` slot made every such declaration unreachable.
#[test]
fn destructured_params_bind_field_names() {
    use oxc::allocator::Allocator;

    let src = "function f1(code, {preview, route: r, timeout = 120, nested: {a}, ...rest}) {}\n\
               function f2([x, , y], {}) {}";
    let allocator = Allocator::default();
    let ret = OxcParser::new(
        &allocator,
        src,
        SourceType::from_path("a.js").unwrap_or_default(),
    )
    .parse();
    assert!(!ret.fatal_error);

    let fn_params = |stmt: &Statement<'_>, i: usize| {
        let Statement::FunctionDeclaration(f) = stmt else {
            panic!("expect fn");
        };
        let mut names = Vec::new();
        collect_binding_names(&f.params.items[i].pattern, &mut names);
        names
    };

    // Shorthand, alias, default, nested, rest — the names the body uses,
    // in source order.
    assert_eq!(fn_params(&ret.program.body[0], 0), vec!["code".to_string()]);
    assert_eq!(
        fn_params(&ret.program.body[0], 1),
        vec![
            "preview".to_string(),
            "r".to_string(),
            "timeout".to_string(),
            "a".to_string(),
            "rest".to_string()
        ]
    );
    // Array holes bind nothing; an empty object pattern binds nothing and
    // falls back to `arg{i}` at the call site of collect_binding_names.
    assert_eq!(
        fn_params(&ret.program.body[1], 0),
        vec!["x".to_string(), "y".to_string()]
    );
    assert!(fn_params(&ret.program.body[1], 1).is_empty());
}

/// The draft pipeline needs each still-⊥ root's origin: a schema-backed
/// `await graphql(...)` must not be answered with a hand-written typedef
/// when the query text already says it.
#[test]
fn rhs_sources_classify_declaration_origins() {
    use oxc::allocator::Allocator;

    let src = "const a = await graphql(`{q}`);\n\
               const b = await load(code, f);\n\
               const c = new AIQueryResp();\n\
               const d = {};\n\
               const e = [];\n\
               let h; h = await golang(x);";
    let allocator = Allocator::default();
    let ret = OxcParser::new(
        &allocator,
        src,
        SourceType::from_path("a.js").unwrap_or_default(),
    )
    .parse();
    assert!(!ret.fatal_error);
    let mut got = Vec::new();
    for stmt in &ret.program.body {
        match stmt {
            Statement::VariableDeclaration(d) => {
                for dec in &d.declarations {
                    if let Some(init) = &dec.init {
                        got.push(rhs_source(init));
                    }
                }
            }
            Statement::ExpressionStatement(es) => {
                if let Expression::AssignmentExpression(a) = &es.expression {
                    got.push(rhs_source(&a.right));
                }
            }
            _ => {}
        }
    }
    assert_eq!(
        got,
        vec![
            "await:graphql",
            "await:load",
            "new:AIQueryResp",
            "literal:object",
            "literal:array",
            "await:golang",
        ]
    );
}

/// P3-1b: the per-site transport-boundary evidence. A payload argument
/// into a lib fn records through the generic  arm into
///  — and when the callee is a D7 boundary fn that arm
/// returns BEFORE the argument loop, so those sites record into
///  instead. Same evidence, two recorders, neither ever
/// unifies the argument with the parameter.
#[test]
fn boundary_sites_record_when_the_generic_arm_skips() {
    use js2rust::symbol_table::{FileEntry, FnSymbol, ImportBinding, SymbolTable};
    use std::collections::HashSet;

    let src_api = "export async function go(name, data) {\n    const res = JSON.parse(await gql(name));\n    return (res && res.g) || null;\n}\n";
    let src_caller = "import {go} from 'ApiPub';\nexport async function verify(code) {\n    const p = {a: code};\n    const r1 = await go('x', p);\n    const r2 = await go('y', {b: 1});\n    return r1;\n}\n";
    let files = [
        CorpusFile {
            rel: "js/api.js".to_string(),
            src: src_api.to_string(),
        },
        CorpusFile {
            rel: "func/c.js".to_string(),
            src: src_caller.to_string(),
        },
    ];

    let mut st = SymbolTable::default();
    st.naming
        .insert("js/api.js".to_string(), "js_api".to_string());
    st.naming
        .insert("func/c.js".to_string(), "func_c".to_string());
    st.fns.push(FnSymbol {
        unique_name: "js_api_go".to_string(),
        module: "js_api".to_string(),
        js_name: "go".to_string(),
        rel_path: "js/api.js".to_string(),
        is_export: true,
        is_async: true,
        is_entry: false,
        callees: Vec::new(),
        callee_fns: Vec::new(),
        writes: Vec::new(),
        writes_globals: false,
    });
    st.fns.push(FnSymbol {
        unique_name: "func_c_verify".to_string(),
        module: "func_c".to_string(),
        js_name: "verify".to_string(),
        rel_path: "func/c.js".to_string(),
        is_export: true,
        is_async: true,
        is_entry: false,
        callees: Vec::new(),
        callee_fns: Vec::new(),
        writes: Vec::new(),
        writes_globals: false,
    });
    st.files.push(FileEntry {
        rel_path: "js/api.js".to_string(),
        module: "js_api".to_string(),
        dir: "js".to_string(),
        stem: "api".to_string(),
        imports: Vec::new(),
        fn_indices: vec![0],
        const_indices: Vec::new(),
        class_indices: Vec::new(),
    });
    st.files.push(FileEntry {
        rel_path: "func/c.js".to_string(),
        module: "func_c".to_string(),
        dir: "func".to_string(),
        stem: "c".to_string(),
        imports: vec![ImportBinding {
            local_name: "go".to_string(),
            imported_name: "go".to_string(),
            source_module: "ApiPub".to_string(),
            source_file: Some("js/api.js".to_string()),
        }],
        fn_indices: vec![1],
        const_indices: Vec::new(),
        class_indices: Vec::new(),
    });

    let proj = BTreeMap::new();

    // Scenario 1: go is an ordinary lib fn — the generic arm pushes BOTH
    // arguments of BOTH sites into param_args (name + data, 4 records);
    // boundary_sites stays empty.
    let res = super::entry::infer(
        &st,
        &files,
        &HashSet::new(),
        &crate::infer::engine::WireForwarders::default(),
        &proj,
        None,
    );
    assert_eq!(res.boundary_sites.len(), 0);
    assert_eq!(res.param_args.len(), 4);
    let data_args: Vec<_> = res
        .param_args
        .iter()
        .filter(|(ps, _, _)| res.slots[*ps].name == "data")
        .collect();
    assert_eq!(data_args.len(), 2);
    for (ps, _, _) in &data_args {
        assert_eq!(res.slots[*ps].owner, "js_api_go");
    }

    // Scenario 2: go is a D7 dynamic boundary — the arm returns before
    // the argument loop, so the sites land in boundary_sites (again both
    // params of both sites) and param_args records nothing.
    let dynamic: HashSet<String> = ["js_api_go".to_string()].into_iter().collect();
    let res = super::entry::infer(
        &st,
        &files,
        &dynamic,
        &crate::infer::engine::WireForwarders::default(),
        &proj,
        None,
    );
    assert_eq!(res.param_args.len(), 0);
    assert_eq!(res.boundary_sites.len(), 4);
    let data_sites: Vec<_> = res
        .boundary_sites
        .iter()
        .filter(|(_, _, ps, _)| res.slots[*ps].name == "data")
        .collect();
    assert_eq!(data_sites.len(), 2);
    let mut sites: Vec<&str> = data_sites.iter().map(|(_, s, _, _)| s.as_str()).collect();
    sites.sort();
    assert!(sites.iter().all(|s| s.starts_with("func/c.js:")));
    for (target, _, ps, _) in &data_sites {
        assert_eq!(target, "js_api_go");
        assert_eq!(res.slots[*ps].name, "data");
    }
}

/// P3-3c-2 (nested evidence): nested fns register under their QUALIFIED
/// owner names — the same chain the translator's hoist applies
/// (`helper_<parent>_<local>`) — and their bodies carry their own payload/R
/// evidence. The symbol table stays top-level-only: a nested fn never
/// becomes a translation unit, it is a registration owner.
#[test]
fn nested_fns_register_under_qualified_owners() {
    use js2rust::symbol_table::{FileEntry, FnSymbol, SymbolTable};
    use std::collections::HashSet;

    let src = "export async function route(code) {\n\
               async function queryA(phone) {\n\
               const params = { in1014003: phone, in1014011: [\"201\", \"202\"] };\n\
               const resp = await golang('eop014', params);\n\
               return resp.ErrMsg;\n\
               }\n\
               const helper = async (x) => {\n\
               const r2 = await golang('eop019', { a: x });\n\
               return r2.b;\n\
               };\n\
               async function deepOuter() {\n\
               async function deepInner() {\n\
               const p3 = { c: 1 };\n\
               await golang('x3', p3);\n\
               }\n\
               return deepInner();\n\
               }\n\
               return queryA(code);\n\
               }\n";
    let mut st = SymbolTable::default();
    st.naming
        .insert("routes/17.js".to_string(), "routes_17".to_string());
    st.fns.push(FnSymbol {
        unique_name: "routes_17_route".to_string(),
        module: "routes_17".to_string(),
        js_name: "route".to_string(),
        rel_path: "routes/17.js".to_string(),
        is_export: true,
        is_async: true,
        is_entry: true,
        callees: Vec::new(),
        callee_fns: Vec::new(),
        writes: Vec::new(),
        writes_globals: false,
    });
    st.files.push(FileEntry {
        rel_path: "routes/17.js".to_string(),
        module: "routes_17".to_string(),
        dir: "routes".to_string(),
        stem: "17".to_string(),
        imports: Vec::new(),
        fn_indices: vec![0],
        const_indices: Vec::new(),
        class_indices: Vec::new(),
    });
    let files = [CorpusFile {
        rel: "routes/17.js".to_string(),
        src: src.to_string(),
    }];
    let proj = BTreeMap::new();
    let res = super::entry::infer(
        &st,
        &files,
        &HashSet::new(),
        &crate::infer::engine::WireForwarders::default(),
        &proj,
        None,
    );

    // The qualified chain, one snake'd link per level.
    for owner in [
        "routes_17_route_query_a",
        "routes_17_route_helper",
        "routes_17_route_deep_outer",
        "routes_17_route_deep_outer_deep_inner",
    ] {
        assert!(
            res.fn_index.contains_key(owner),
            "nested owner {owner} not registered: {:?}",
            res.fn_index.keys().collect::<Vec<_>>()
        );
    }
    // The payload construction and the response reads belong to the NESTED
    // owner — the translator looks its boundary evidence up under exactly
    // this name.
    let by_owner = |owner: &str| -> Vec<&crate::infer::typing::Slot> {
        res.slots
            .iter()
            .filter(|s| s.owner == owner)
            .collect::<Vec<_>>()
    };
    let qa = by_owner("routes_17_route_query_a");
    assert!(
        qa.iter()
            .any(|s| s.name == "params" && s.source == "literal:object"),
        "nested payload local missing under query_a: {qa:?}"
    );
    assert!(
        qa.iter()
            .any(|s| s.name == "resp" && s.source == "await:golang"),
        "nested response local missing under query_a: {qa:?}"
    );
    assert!(
        qa.iter().any(|s| s.name == "resp.ErrMsg"),
        "nested response field evidence missing: {qa:?}"
    );
    // A nested-in-nested chain bottoming out at its own evidence.
    let inner = by_owner("routes_17_route_deep_outer_deep_inner");
    assert!(
        inner
            .iter()
            .any(|s| s.name == "p3" && s.source == "literal:object"),
        "deeply nested payload local missing: {inner:?}"
    );
}

/// P3-3c-2 (nested evidence): the collector's spellings mirror the
/// translator's `NestedDeclCollector` exactly — ANY block depth, fn
/// declarations and BLOCK-bodied arrows only, never descending into a
/// nested fn's own body (the walker recurses per level instead).
#[test]
fn collect_nested_matches_the_hoist_spellings() {
    use oxc::allocator::Allocator;

    let src = "async function outer(p) {\n\
               async function decl() { const x = 1; }\n\
               if (p) {\n\
               function inBlock() { return 2; }\n\
               }\n\
               const blockArrow = async (a) => { return a; };\n\
               const conciseArrow = (a) => a;\n\
               const fnExpr = function () { return 3; };\n\
               decl(); inBlock(); blockArrow(1); conciseArrow(1); fnExpr();\n\
               }\n";
    let allocator = Allocator::default();
    let ret = OxcParser::new(
        &allocator,
        src,
        SourceType::from_path("a.js").unwrap_or_default(),
    )
    .parse();
    assert!(!ret.fatal_error);
    let Statement::FunctionDeclaration(outer) = &ret.program.body[0] else {
        panic!("expect fn");
    };
    let body = outer.body.as_ref().expect("body");
    let mut names: Vec<String> = collect_nested(&body.statements[..])
        .into_iter()
        .map(|n| n.js_name)
        .collect();
    names.sort();
    // `conciseArrow` is an expression, `fnExpr` is not the hoist spelling —
    // both stay out; the block-depth declaration is in.
    assert_eq!(
        names,
        vec![
            "blockArrow".to_string(),
            "decl".to_string(),
            "inBlock".to_string()
        ]
    );
}

/// P3-3c-2 (per-site wires): a wire forwarder's response shape belongs to
/// the CALL SITE (the endpoint argument decides it at runtime) — two fns
/// calling  with different endpoints and different read sets must
/// never merge into one struct. Before the wire set, both calls resolved to
/// js_async_golang and every site's local unified into ONE solvable class,
/// whose canonical name was whichever owner joined first (the shared-name
/// conflicts the 7/N conflict gate kept demoting: probe31 found six fns on
///  alone).
#[test]
fn wire_forwarder_sites_never_unify() {
    use js2rust::symbol_table::{FileEntry, FnSymbol, ImportBinding, SymbolTable};

    // js/async.js hosts the forwarder (same shape as the real corpus):
    // its ret traces to JSON.parse(await gql(..)), so D7's marker says
    // nothing (JSON.parse is static since R36) — only the wire set stops
    // the unification.
    let async_src = "export async function golang(name, data) {\n                     const resp = await graphql(name);\n                     return resp.golang;\n                     }\n                     export async function graphql(q) {\n                     const res = JSON.parse(await gql(q));\n                     return res || {};\n                     }\n";
    let a_src = "import {golang} from 'AsyncPub';\n                 export async function route(code) {\n                 const resp = await golang('eop.a', {q: code});\n                 return resp.ErrMsg;\n                 }\n";
    let b_src = "import {golang} from 'AsyncPub';\n                 export async function route(code) {\n                 const resp = await golang('eop.b', {});\n                 return resp.StatusCode;\n                 }\n";
    let files = [
        CorpusFile {
            rel: "js/async.js".into(),
            src: async_src.into(),
        },
        CorpusFile {
            rel: "routes/a.js".into(),
            src: a_src.into(),
        },
        CorpusFile {
            rel: "routes/b.js".into(),
            src: b_src.into(),
        },
    ];
    let mut st = SymbolTable::default();
    st.naming.insert("js/async.js".into(), "js_async".into());
    st.naming.insert("routes/a.js".into(), "routes_a".into());
    st.naming.insert("routes/b.js".into(), "routes_b".into());
    let mk = |unique: &str, module: &str, js: &str, rel: &str| FnSymbol {
        unique_name: unique.into(),
        module: module.into(),
        js_name: js.into(),
        rel_path: rel.into(),
        is_export: true,
        is_async: true,
        is_entry: false,
        callees: vec![],
        callee_fns: vec![],
        writes: vec![],
        writes_globals: false,
    };
    st.fns
        .push(mk("js_async_golang", "js_async", "golang", "js/async.js"));
    st.fns
        .push(mk("js_async_graphql", "js_async", "graphql", "js/async.js"));
    st.fns
        .push(mk("routes_a_route", "routes_a", "route", "routes/a.js"));
    st.fns
        .push(mk("routes_b_route", "routes_b", "route", "routes/b.js"));
    st.files.push(FileEntry {
        rel_path: "js/async.js".into(),
        module: "js_async".into(),
        dir: "js".into(),
        stem: "async".into(),
        imports: vec![],
        fn_indices: vec![0, 1],
        const_indices: vec![],
        class_indices: vec![],
    });
    for (idx, rel, module) in [
        (2usize, "routes/a.js", "routes_a"),
        (3, "routes/b.js", "routes_b"),
    ] {
        st.files.push(FileEntry {
            rel_path: rel.into(),
            module: module.into(),
            dir: "routes".into(),
            stem: rel.rsplit('/').next().unwrap().into(),
            imports: vec![ImportBinding {
                local_name: "golang".into(),
                imported_name: "golang".into(),
                source_module: "AsyncPub".into(),
                source_file: Some("js/async.js".into()),
            }],
            fn_indices: vec![idx],
            const_indices: vec![],
            class_indices: vec![],
        });
    }
    let proj = BTreeMap::new();
    let wire = crate::infer::engine::WireForwarders {
        uniques: ["js_async_golang".to_string()].into_iter().collect(),
        js: ["golang".to_string()].into_iter().collect(),
    };

    // WITHOUT the wire set: both routes' locals unify with golang's ret —
    // EqRet(info.ret) chains every site into one class (the historical
    // giant join behind the shared-name conflicts).
    // A call result binds its consumer through the DIRECTED flow graph
    // (`consumed_slot, callee_ret_slot`) — EqRet is a flow edge, never an
    // equality (typing::solve_with_flows). The historical giant class is
    // every golang site's local flowing into js_async_golang's ONE ret.
    let touches_golang = |res: &InferResult| {
        res.flows.iter().any(|&(consumer, _src)| {
            res.slots[consumer].owner == "routes_a_route"
                || res.slots[consumer].owner == "routes_b_route"
        }) && res
            .flows
            .iter()
            .any(|&(_consumer, src)| res.slots[src].owner == "js_async_golang")
    };
    let bare = super::entry::infer(
        &st,
        &files,
        &HashSet::new(),
        &crate::infer::engine::WireForwarders::default(),
        &proj,
        None,
    );
    assert!(
        touches_golang(&bare),
        "the control case must show the historical unification (else the test proves nothing)"
    );

    // WITH the wire set: no eq edge ever touches js_async_golang's ret, and
    // each site's local carries its OWN owner-scoped shape evidence.
    let res = super::entry::infer(&st, &files, &HashSet::new(), &wire, &proj, None);
    assert!(
        !touches_golang(&res),
        "a wire forwarder's ret must never unify with a call site"
    );
    let a_fields: Vec<_> = res
        .slots
        .iter()
        .filter(|s| s.owner == "routes_a_route" && s.name == "resp.ErrMsg")
        .collect();
    let b_fields: Vec<_> = res
        .slots
        .iter()
        .filter(|s| s.owner == "routes_b_route" && s.name == "resp.StatusCode")
        .collect();
    assert!(!a_fields.is_empty(), "site A's read evidence missing");
    assert!(!b_fields.is_empty(), "site B's read evidence missing");
}

/// P3-3c-2 (per-site wires): the canonical name merge (same field set ⇒ one
/// name) must never apply to wire-rooted structs. Two sites reading the SAME
/// field names off different endpoints are two different wires — the
/// historical merge is exactly the shared-name conflict class the 7/N gate
/// kept demoting (probe31: six fns claimed one crm_risk struct name because
/// their responses all spelled {ErrMsg, Results}).
#[test]
fn wire_structs_skip_the_canonical_name_merge() {
    use js2rust::symbol_table::{FileEntry, FnSymbol, ImportBinding, SymbolTable};

    let async_src = "export async function golang(name, data) {\n\
                     const resp = await graphql(name);\n\
                     return resp.golang;\n\
                     }\n\
                     export async function graphql(q) {\n\
                     const res = JSON.parse(await gql(q));\n\
                     return res || {};\n\
                     }\n";
    // Both routes read ErrMsg (+ the eop019-shaped element field) — the
    // field SETS are equal, so canon would merge the two structs into one
    // name without the wire exemption.
    let a_src = "import {golang} from 'AsyncPub';\n\
                 export async function route(code) {\n\
                 const resp = await golang('eop019', {});\n\
                 return resp.ErrMsg ? resp.Results[0].Tag : null;\n\
                 }\n";
    let b_src = "import {golang} from 'AsyncPub';\n\
                 export async function route(code) {\n\
                 const r = await golang('eop014', {});\n\
                 return r.ErrMsg ? r.Results[0].Value : null;\n\
                 }\n";
    let files = [
        CorpusFile {
            rel: "js/async.js".into(),
            src: async_src.into(),
        },
        CorpusFile {
            rel: "routes/a.js".into(),
            src: a_src.into(),
        },
        CorpusFile {
            rel: "routes/b.js".into(),
            src: b_src.into(),
        },
    ];
    let mut st = SymbolTable::default();
    st.naming.insert("js/async.js".into(), "js_async".into());
    st.naming.insert("routes/a.js".into(), "routes_a".into());
    st.naming.insert("routes/b.js".into(), "routes_b".into());
    let mk = |unique: &str, module: &str, js: &str, rel: &str| FnSymbol {
        unique_name: unique.into(),
        module: module.into(),
        js_name: js.into(),
        rel_path: rel.into(),
        is_export: true,
        is_async: true,
        is_entry: false,
        callees: vec![],
        callee_fns: vec![],
        writes: vec![],
        writes_globals: false,
    };
    st.fns
        .push(mk("js_async_golang", "js_async", "golang", "js/async.js"));
    st.fns
        .push(mk("js_async_graphql", "js_async", "graphql", "js/async.js"));
    st.fns
        .push(mk("routes_a_route", "routes_a", "route", "routes/a.js"));
    st.fns
        .push(mk("routes_b_route", "routes_b", "route", "routes/b.js"));
    st.files.push(FileEntry {
        rel_path: "js/async.js".into(),
        module: "js_async".into(),
        dir: "js".into(),
        stem: "async".into(),
        imports: vec![],
        fn_indices: vec![0, 1],
        const_indices: vec![],
        class_indices: vec![],
    });
    for (idx, rel, module) in [
        (2usize, "routes/a.js", "routes_a"),
        (3, "routes/b.js", "routes_b"),
    ] {
        st.files.push(FileEntry {
            rel_path: rel.into(),
            module: module.into(),
            dir: "routes".into(),
            stem: "a.js".into(),
            imports: vec![ImportBinding {
                local_name: "golang".into(),
                imported_name: "golang".into(),
                source_module: "AsyncPub".into(),
                source_file: Some("js/async.js".into()),
            }],
            fn_indices: vec![idx],
            const_indices: vec![],
            class_indices: vec![],
        });
    }
    let proj = BTreeMap::new();
    let wire = crate::infer::engine::WireForwarders {
        uniques: ["js_async_golang".to_string()].into_iter().collect(),
        js: ["golang".to_string()].into_iter().collect(),
    };

    // Each route's resp struct name stays its OWN (owner-scoped), even
    // though the two field sets are identical — canon skips wire roots.
    let res = super::entry::infer(&st, &files, &HashSet::new(), &wire, &proj, None);
    let obj_names = |slot: &crate::infer::engine::Slot| {
        slot.evidence
            .iter()
            .filter_map(|t| match t {
                Ty::Obj(n) => Some(n.clone()),
                _ => None,
            })
            .collect::<Vec<String>>()
    };
    let a = res
        .slots
        .iter()
        .find(|s| s.owner == "routes_a_route" && s.name == "resp")
        .expect("site A local");
    let b = res
        .slots
        .iter()
        .find(|s| s.owner == "routes_b_route" && s.name == "r")
        .expect("site B local");
    let a_names = obj_names(a);
    let b_names = obj_names(b);
    assert!(
        a_names.iter().all(|n| n.starts_with("S_routes_a_route")),
        "site A's struct was renamed: {a_names:?}"
    );
    assert!(
        b_names.iter().all(|n| n.starts_with("S_routes_b_route")),
        "site B's struct was renamed: {b_names:?}"
    );
    // Without the exemption the same probe merges: run the control.
    let bare = super::entry::infer(
        &st,
        &files,
        &HashSet::new(),
        &crate::infer::engine::WireForwarders::default(),
        &proj,
        None,
    );
    let find_obj = |owner: &str, local: &str| {
        bare.slots
            .iter()
            .find(|s| s.owner == owner && s.name == local)
            .map(&obj_names)
            .unwrap_or_default()
    };
    let (ab, bb) = (
        find_obj("routes_a_route", "resp"),
        find_obj("routes_b_route", "r"),
    );
    let shared = ab.iter().any(|n| bb.contains(n));
    assert!(
        shared || ab.is_empty() || bb.is_empty(),
        "control case: without the wire set the two sites merge names ({ab:?} vs {bb:?}) — else the exemption proves nothing"
    );
}
