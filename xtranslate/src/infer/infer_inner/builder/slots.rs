//! Slot plumbing: construction, slot allocation, module globals and struct naming. Pure move out of `infer.rs` (Q1a-3); behaviour frozen.

use super::super::*;

impl<'a> Builder<'a> {
    pub(in crate::infer) fn new(
        st: &'a SymbolTable,
        dynamic: HashSet<String>,
        wire: crate::infer::engine::WireForwarders,
        proj: Projections,
        global: BTreeMap<String, Vec<Ty>>,
        schema: Option<schema::Schema>,
        folded: &'a BTreeMap<(String, String), Val>,
    ) -> Self {
        Self {
            st,
            module: String::new(),
            imports: HashMap::new(),
            local_fns: HashMap::new(),
            file_consts: HashMap::new(),
            slots: Vec::new(),
            eqs: Vec::new(),
            stats: InferStats::default(),
            fn_index: BTreeMap::new(),
            combinators: HashSet::new(),
            dynamic,
            wire,
            wire_structs: HashSet::new(),
            param_args: Vec::new(),
            boundary_sites: Vec::new(),
            flows: Vec::new(),
            cur_file: String::new(),
            lines: typing::LineIndex::default(),
            union_decls: Vec::new(),
            sentinel_decls: Vec::new(),
            iter_bindings: Vec::new(),
            throw_forms: Vec::new(),
            fn_throws: std::collections::BTreeMap::new(),
            dyn_key_pending: Vec::new(),
            align_candidates: Vec::new(),
            proj_evs: Vec::new(),
            globals: Vec::new(),
            folded,
            global_slots: HashMap::new(),
            global_paths: HashMap::new(),
            proj,
            schema,
            global,
            proj_root: None,
            path_slots: HashMap::new(),
            structs: BTreeMap::new(),
            owner: String::new(),
            cur_fn_line: 0,
            param_slots: Vec::new(),
            locals: HashMap::new(),
            ret_slot: None,
            saw_return: false,
        }
    }

    pub(in crate::infer) fn new_slot(&mut self, role: SlotRole, name: &str) -> usize {
        let mut s = Slot::new(self.owner.clone(), role, name);
        s.file = self.cur_file.clone();
        s.line = self.cur_fn_line;
        self.slots.push(s);
        self.stats.slots += 1;
        self.slots.len() - 1
    }

    /// N7b: register this file's module-level `let`/`var` bindings as the
    /// current function's own roots. The evidence machine (member chains,
    /// index/dynamic keys, assignment RHS, `===` tests) then works unchanged,
    /// while the SLOT carries the pseudo-owner `@global:<module>` so the one
    /// binding is shared by every function in the file and reported once.
    ///
    /// Called after `locals.clear()` in `begin_fn`; the slot itself is created
    /// on first sight and reused afterwards (pass 1 and pass 2 agree).
    pub(in crate::infer) fn seed_globals(&mut self) {
        if self.cur_file.is_empty() || self.module.is_empty() {
            return;
        }
        let decls: Vec<(String, String)> = self
            .st
            .consts
            .iter()
            .filter(|c| c.rel_path == self.cur_file && c.is_mutable)
            .map(|c| (c.js_name.clone(), c.module.clone()))
            .collect();
        for (name, module) in decls {
            let key = format!("{module}:{name}");
            let slot = match self.global_slots.get(&key) {
                Some(&s) => s,
                None => {
                    let mut s =
                        Slot::new(format!("@global:{module}"), SlotRole::Global, name.as_str());
                    s.file = self.cur_file.clone();
                    // The binding's declaration line: the file's const record
                    // has no line, so anchor at the first body line seen (0 =
                    // unknown) rather than inventing one.
                    s.line = 0;
                    self.slots.push(s);
                    self.stats.slots += 1;
                    self.stats.globals += 1;
                    let i = self.slots.len() - 1;
                    self.global_slots.insert(key, i);
                    self.globals.push(GlobalBinding {
                        module: module.clone(),
                        js_name: name.clone(),
                        file: self.cur_file.clone(),
                        slot: i,
                    });
                    i
                }
            };
            self.locals.insert(name, slot);
        }
    }

    /// Member slot for a path rooted at a mutable module binding. One slot per
    /// (module, path), owner `@global:<module>`.
    pub(in crate::infer) fn global_slot_for(&mut self, path: &str) -> usize {
        let key = format!("{}|{}", self.module, path);
        if let Some(&s) = self.global_paths.get(&key) {
            return s;
        }
        let root = path.split('.').next().unwrap_or(path);
        let s = if path == root {
            // The root slot was created by seed_globals and is in `locals`.
            self.locals.get(root).copied().expect("global root seeded")
        } else {
            let mut s = Slot::new(format!("@global:{}", self.module), SlotRole::Field, path);
            s.file = self.cur_file.clone();
            s.line = 0;
            self.slots.push(s);
            self.stats.slots += 1;
            self.slots.len() - 1
        };
        self.global_paths.insert(key, s);
        s
    }

    pub(in crate::infer) fn get_local(&self, name: &str) -> Option<usize> {
        if let Some(&s) = self.locals.get(name) {
            return Some(s);
        }
        self.param_slots
            .iter()
            .copied()
            .find(|&s| self.slots[s].name == name)
    }

    pub(in crate::infer) fn local_or_new(&mut self, name: &str) -> usize {
        if let Some(s) = self.get_local(name) {
            return s;
        }
        let s = self.new_slot(SlotRole::Local, name);
        self.locals.insert(name.to_string(), s);
        self.stats.locals += 1;
        s
    }

    /// Struct member slot for a dotted path ("req.body.items"). The root of
    /// the path reuses the param/local slot, so structural evidence lands on
    /// the same class as assignments to the whole value.
    ///
    /// N7b: a path rooted at a mutable MODULE binding goes to the module's
    /// pseudo-owner instead — the binding is file-scoped, so its evidence must
    /// not split into one slot per function.
    pub(in crate::infer) fn slot_for(&mut self, path: &str) -> usize {
        let root = path.split('.').next().unwrap_or(path);
        if let Some(&base) = self.locals.get(root) {
            if matches!(self.slots[base].role, SlotRole::Global) {
                return self.global_slot_for(path);
            }
        }
        if let Some(&s) = self.path_slots.get(path) {
            return s;
        }
        let base = self.local_or_new(root);
        if path == root {
            self.path_slots.insert(path.to_string(), base);
            return base;
        }
        let s = self.new_slot(SlotRole::Field, path);
        self.path_slots.insert(path.to_string(), s);
        s
    }

    /// Registry name for the struct observed at a path inside the current fn.
    pub(in crate::infer) fn struct_name(&self, path: &str) -> String {
        let norm = path.replace('.', "_").replace("[]", "_elem");
        format!("S_{}_{}", self.owner, norm)
    }

    /// A shared global read (R33): an imported module constant (`DAY_MS`
    /// from SyncPub) or a same-file top-level const behaves as a typed
    /// zero-argument host call. The type comes from the corpus LITERAL
    /// (N1/R34: never from `[constants]` in js2rust.toml), so `10 * DAY_MS`
    /// is i64 arithmetic, not ⊥. Free identifiers that resolve to nothing
    /// (runtime globals like `isPreview`) stay ⊥ — the weak-string default
    /// (R30) owns them; the plan's N3 reverse inference was measured empty
    /// and dropped (2026-12-06).
    ///
    /// N7a: the FOLDED value wins — `const X = 10 * 60 * 1000` has no literal
    /// in the symbol table, but its folded value is 600000 (i64).
    pub(in crate::infer) fn global_const_ty(&self, name: &str) -> Option<Ty> {
        // N7a: folded module const, same file first, then the import map.
        let file_key = (self.module.clone(), name.to_string());
        if let Some(v) = self.folded.get(&file_key) {
            return Some(v.ty());
        }
        if let Some((module, imported)) = self.imports.get(name) {
            if let Some(v) = self.folded.get(&(module.clone(), imported.clone())) {
                return Some(v.ty());
            }
        }
        // Same-file const: `const CACHE_TTL = 3600;` above the fn.
        if let Some(t) = self.file_consts.get(name) {
            return Some(t.clone());
        }
        // Imported: `import { DAY_MS } from "SyncPub"` — imports carry
        // (source module, imported name).
        let (module, imported) = self.imports.get(name)?;
        let sym = self.st.const_by(module, imported)?;
        sym.literal.as_ref().and_then(const_literal_ty)
    }
}
