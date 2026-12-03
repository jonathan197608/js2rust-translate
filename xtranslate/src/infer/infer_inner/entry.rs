//! Stage-B entry point (`infer`) and the module-constant folding it needs.
//! Pure move out of `infer.rs` (Q1a-5b); behaviour frozen.

use super::super::schema;
use super::*;
use oxc::parser::Parser as OxcParser;

/// Run stage B over every corpus file, using the translator's own symbol table
/// for cross-module callee resolution.
pub(crate) fn infer(
    st: &SymbolTable,
    files: &[CorpusFile],
    dynamic: &HashSet<String>,
    proj: &Projections,
    schema: Option<schema::Schema>,
) -> InferResult {
    // N7a: fold module consts BEFORE the scan — every consumer (file consts,
    // imported consts, array/object literals, `10 * DAY_MS`) then reads one
    // truth: the final literal value.
    let folded = fold_module_consts(st, files);
    let mut b = Builder::new(
        st,
        dynamic.clone(),
        proj.clone(),
        crate::infer::project::global_fields(proj),
        schema,
        &folded,
    );
    b.stats.consts_folded = folded.len();
    // Seed the struct registry with the projection field sets so joins and
    // subset rules see schema shapes as ground truth.
    for (name, fields) in proj {
        let set: BTreeSet<String> = fields.iter().map(|(f, _)| f.clone()).collect();
        b.structs.entry(name.clone()).or_default().extend(set);
    }
    b.stats.files = files.len();

    for slots_only in [true, false] {
        for file in files {
            let allocator = oxc::allocator::Allocator::default();
            let stype = SourceType::from_path(&file.rel).unwrap_or_default();
            let ret = OxcParser::new(&allocator, &file.src, stype).parse();
            if ret.fatal_error {
                continue;
            }

            b.module = st.module_of_path(&file.rel).unwrap_or_default();
            b.imports.clear();
            b.local_fns.clear();
            b.file_consts.clear();
            b.cur_file = file.rel.clone();
            // R22 + N7a: same-file top-level consts are typed from their
            // FOLDED value first (a literal alone misses `10 * DAY_MS`), then
            // from the symbol-table literal.
            for c in st.consts.iter().filter(|c| c.rel_path == file.rel) {
                if c.is_mutable {
                    continue;
                }
                let key = (c.module.clone(), c.js_name.clone());
                if let Some(v) = folded.get(&key) {
                    b.file_consts.insert(c.js_name.clone(), v.ty());
                } else if let Some(t) = c.literal.as_ref().and_then(const_literal_ty) {
                    b.file_consts.insert(c.js_name.clone(), t);
                }
            }
            b.lines = crate::infer::typing::LineIndex::new(&file.src);
            b.proj_root = proj_root_for(&file.rel, proj);
            if let Some(entry) = st.file(&file.rel) {
                for ib in &entry.imports {
                    if let Some(sf) = &ib.source_file {
                        if let Some(m) = st.module_of_path(sf) {
                            b.imports
                                .insert(ib.local_name.clone(), (m, ib.imported_name.clone()));
                        }
                    }
                }
                for &i in &entry.fn_indices {
                    let f = &st.fns[i];
                    b.local_fns.insert(f.js_name.clone(), f.unique_name.clone());
                }
            } else {
                // File outside the symbol table's kinds (rare): still index local fns.
                for f in st.fns.iter().filter(|f| f.rel_path == file.rel) {
                    b.local_fns.insert(f.js_name.clone(), f.unique_name.clone());
                }
            }

            let mut nodes: HashMap<String, FnNode<'_>> = HashMap::new();
            collect_top_level(&ret.program.body, &mut nodes);
            if nodes.is_empty() {
                continue;
            }

            let indices: Vec<usize> = st
                .fns
                .iter()
                .enumerate()
                .filter(|(_, f)| f.rel_path == file.rel)
                .map(|(i, _)| i)
                .collect();
            for i in indices {
                let fs = &st.fns[i];
                match nodes.get(&fs.js_name) {
                    Some(node) => begin_fn(&mut b, fs, node, &file.src, slots_only),
                    None => {
                        if slots_only {
                            b.stats.fns_skipped_no_node += 1;
                        }
                    }
                }
            }
        }
    }

    // Canonicalize struct names: the same field set discovered in different
    // functions (e.g. newRoute/newMsg both returning `{res}`) becomes ONE
    // name, so equal shapes join instead of conflicting on their origin.
    let mut by_fields: BTreeMap<BTreeSet<String>, Vec<String>> = BTreeMap::new();
    for (name, fields) in &b.structs {
        by_fields
            .entry(fields.clone())
            .or_default()
            .push(name.clone());
    }
    let mut canon: HashMap<String, String> = HashMap::new();
    for (_, mut names) in by_fields {
        if names.len() > 1 {
            names.sort();
            let canonical = names[0].clone();
            for n in names {
                canon.insert(n, canonical.clone());
            }
        }
    }
    if !canon.is_empty() {
        let mut merged: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (name, fields) in b.structs {
            let key = canon.get(&name).cloned().unwrap_or(name);
            merged.entry(key).or_default().extend(fields);
        }
        b.structs = merged;
        for slot in &mut b.slots {
            for ev in &mut slot.evidence {
                canon_ty(ev, &canon);
            }
        }
        // Candidates recorded during the scan carry PRE-canonical struct
        // names. Without this rewrite the propagation stage looked them up in
        // the canonical registry, found nothing, and reported a phantom
        // conflict — which then accused subset-shaped call sites (passing
        // `{myself}` / `{import}` parts of one target struct) of varying.
        for (_, cand, _) in &mut b.param_args {
            if let ArgTy::Known(t) = cand {
                canon_ty(t, &canon);
            }
        }
        // S1 candidates carry PRE-canonical corpus shape names; rewrite so the
        // alignment pass looks them up in the canonical registry.
        b.align_candidates.iter_mut().for_each(|c| {
            if let Some(name) = canon.get(&c.infer_name) {
                c.infer_name = name.clone();
            }
        });
    }

    InferResult {
        slots: b.slots,
        eqs: b.eqs,
        stats: b.stats,
        fn_index: b.fn_index,
        structs: b.structs,
        param_args: b.param_args,
        flows: b.flows,
        union_decls: b.union_decls,
        sentinel_decls: b.sentinel_decls,
        iter_bindings: b.iter_bindings,
        align_candidates: b.align_candidates,
        globals: b.globals,
        folded,
    }
}

/// N7a: fold every module-level `const` initializer to its final literal
/// value, iterating to a fixpoint so cross-module references resolve (a
/// cycle simply never folds). Keyed (module, js name).
///
/// Mutable `let`/`var` bindings are NOT folded — they have no final value;
/// their type comes from usage (N7b).
pub(super) fn fold_module_consts(
    st: &SymbolTable,
    files: &[CorpusFile],
) -> BTreeMap<(String, String), Val> {
    let mut vals: BTreeMap<(String, String), Val> = BTreeMap::new();
    // Bounded: JS module graphs are shallow in practice, and an unresolved
    // cycle must not spin. Unfolded entries stay absent (= unfoldable).
    for _round in 0..6 {
        let mut fresh: Vec<((String, String), Val)> = Vec::new();
        for file in files {
            // A file outside the symbol table still folds its LOCAL consts —
            // it just has no imports to resolve.
            let fentry = st.file(&file.rel);
            let module = st.module_of_path(&file.rel).unwrap_or_default();
            if module.is_empty() {
                continue;
            }
            let allocator = oxc::allocator::Allocator::default();
            let stype = SourceType::from_path(&file.rel).unwrap_or_default();
            let ret = OxcParser::new(&allocator, &file.src, stype).parse();
            if ret.fatal_error {
                continue;
            }
            // Import map for this file: local name -> (module, imported).
            let mut imports: HashMap<String, (String, String)> = HashMap::new();
            if let Some(fentry) = fentry {
                for ib in &fentry.imports {
                    if let Some(sf) = &ib.source_file {
                        if let Some(m) = st.module_of_path(sf) {
                            imports.insert(ib.local_name.clone(), (m, ib.imported_name.clone()));
                        }
                    }
                }
            }
            let lookup = |n: &str| -> Option<Val> {
                vals.get(&(module.clone(), n.to_string()))
                    .cloned()
                    .or_else(|| {
                        let (m, imported) = imports.get(n)?;
                        vals.get(&(m.clone(), imported.clone())).cloned()
                    })
            };
            for stmt in &ret.program.body {
                for decl in top_level_const_decls(stmt) {
                    let Some(name) = decl.id.get_identifier_name() else {
                        continue;
                    };
                    let key = (module.clone(), name.to_string());
                    if vals.contains_key(&key) || fresh.iter().any(|(k, _)| *k == key) {
                        continue;
                    }
                    let Some(init) = &decl.init else {
                        continue;
                    };
                    if let Some(v) = crate::infer::consteval::fold(init, &lookup) {
                        fresh.push((key, v));
                    }
                }
            }
        }
        if fresh.is_empty() {
            break;
        }
        for (k, v) in fresh {
            vals.insert(k, v);
        }
    }
    vals
}

/// The `const` declarators a top-level statement contributes (a plain
/// declaration or an `export const`). `let`/`var` are skipped: mutable
/// bindings are N7b's business, never folded.
fn top_level_const_decls<'b, 'a>(stmt: &'b Statement<'a>) -> Vec<&'b VariableDeclarator<'a>> {
    let decl = match stmt {
        Statement::VariableDeclaration(v) if v.kind == VariableDeclarationKind::Const => v,
        Statement::ExportDeclaration(e) => match &e.declaration {
            Declaration::VariableDeclaration(v) if v.kind == VariableDeclarationKind::Const => v,
            _ => return Vec::new(),
        },
        _ => return Vec::new(),
    };
    decl.declarations.iter().collect()
}

/// Recursively rewrite struct names inside a type to their canonical form.
fn canon_ty(t: &mut Ty, canon: &HashMap<String, String>) {
    match t {
        Ty::Obj(name) => {
            if let Some(c) = canon.get(name) {
                *name = c.clone();
            }
        }
        Ty::Array(inner) | Ty::Opt(inner) => canon_ty(inner, canon),
        Ty::Callback(params) => {
            for p in params {
                canon_ty(p, canon);
            }
        }
        _ => {}
    }
}

/// The Ty of a simple module-level const initializer (number/string/bool
/// as recorded by symbol_table). Numbers stay i64 unless recorded as float.
pub(super) fn const_literal_ty(lit: &js2rust::symbol_table::ConstLiteral) -> Option<Ty> {
    match lit.kind.as_str() {
        "num" => Some(Ty::I64),
        "float" => Some(Ty::F64),
        "str" => Some(Ty::Str),
        "bool" => Some(Ty::Bool),
        _ => None,
    }
}
