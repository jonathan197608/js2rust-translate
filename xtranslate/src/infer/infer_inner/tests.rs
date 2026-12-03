//! Unit tests for the stage-B inference (moved verbatim out of infer.rs,
//! Q1a-6). They build a `Builder` directly and read the corpus-side helpers.

use super::entry::fold_module_consts;
use super::*;
use oxc::parser::Parser as OxcParser;

/// R22: a module-level const initializer types the shared global read.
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
