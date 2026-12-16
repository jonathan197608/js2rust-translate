//! JSDoc suggestion rendering for slots that still need an annotation. Pure move out of `sv_typing.rs` (Q1b-4); behaviour frozen.

use super::common::*;
use crate::infer::passes::call_propagation::path_type_key;
use crate::infer::typing;
use std::collections::{BTreeMap, BTreeSet};

/// Paste-ready JSDoc drafts for the corpus owner, generated from the same
/// solved types the ticket uses (same run, same baseline — numbers reconcile).
///
/// Two sources only in phase 1:
/// * `inferred` — the slot solved to a type but carries no declaration: the
///   corpus only lacks the doc line, so the draft is a refill.
/// * `cross-fn` — a member path of a PARAMETER root is still ⊥, but the SAME
///   path has one unique type in other functions. Two different types at one
///   path is a corpus defect (D4/D5), never a draft.
pub(crate) fn render_jsdoc_suggestions(
    res: &crate::infer::engine::InferResult,
    solved: &[typing::Ty],
    st: &js2rust::symbol_table::SymbolTable,
    baseline: &str,
    typedefs: &BTreeMap<String, BTreeMap<String, crate::infer::typing::Ty>>,
    // R29: slots the platform signature typed (`code`, the payload object).
    // Annotating them would restate a contract the config already owns.
    entry_typed: &BTreeSet<usize>,
) -> String {
    // Cross-function evidence per member path. Slots without evidence are
    // skipped: a fallback-typed member is a guess and must never become a
    // corpus suggestion. (Identity across functions is enforced where it
    // matters — the conflict list — because a suggestion is advisory and the
    // ambiguous/missing cases are already withheld.)
    // path -> type identity -> rendered type (see `path_type_key`: `?.`-driven
    // nullability and the two object flavours are the same identity).
    let mut path_tys: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    for (i, s) in res.slots.iter().enumerate() {
        if !matches!(s.role, crate::infer::typing::SlotRole::Field) || s.evidence.is_empty() {
            continue;
        }
        if let Some(t) = ty_to_jsdoc(&solved[i]) {
            let key = path_type_key(&solved[i]);
            path_tys
                .entry(s.name.clone())
                .or_default()
                .entry(key)
                .or_insert(t);
        }
    }

    // Dotted drafts: parameter-root member paths still ⊥ with unique evidence.
    let mut dotted: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    let mut dotted_ok = 0usize;
    let mut dotted_ambiguous: BTreeSet<String> = BTreeSet::new();
    let mut dotted_no_evidence = 0usize;
    for (i, s) in res.slots.iter().enumerate() {
        if !matches!(s.role, crate::infer::typing::SlotRole::Field)
            || !matches!(solved[i], crate::infer::typing::Ty::Unknown)
        {
            continue;
        }
        let Some(info) = res.fn_index.get(&s.owner) else {
            continue;
        };
        let root = s.name.split('.').next().unwrap_or("");
        if !info.param_names.iter().any(|n| n == root) {
            continue;
        }
        match path_tys.get(&s.name) {
            None => dotted_no_evidence += 1,
            Some(ts) if ts.len() == 1 => {
                let t = ts.values().next().unwrap().clone();
                dotted
                    .entry(s.owner.clone())
                    .or_default()
                    .push((s.name.clone(), t));
                dotted_ok += 1;
            }
            Some(_) => {
                dotted_ambiguous.insert(s.name.clone());
            }
        }
    }

    struct Draft {
        file: String,
        line: u32,
        js: String,
        sources: BTreeSet<&'static str>,
        body: Vec<String>,
    }
    // Suggestions that rest on approximate evidence only: they need a human
    // decision, so they keep their paste block and their own section.
    let mut drafts_weak: Vec<Draft> = Vec::new();
    let mut n_param = 0usize;
    let mut n_ret = 0usize;
    let mut n_param_weak = 0usize;
    let mut n_ret_weak = 0usize;
    // Type -> count, for the determined bucket: the draft used to repeat 500
    // identical `@param {Object}` blocks; the distribution says the same thing
    // in a dozen rows.
    let mut param_types: BTreeMap<String, usize> = BTreeMap::new();
    let mut ret_types: BTreeMap<String, usize> = BTreeMap::new();
    // R30 (2026-12-02): an undeclared `string` / `string|null` is already the
    // default (`Option<&str>` for parameters, `Option<String>` for returns and
    // fields), so drafting it would ask upstream for a line that changes
    // nothing. Only NON-string types need a declaration.
    let mut n_defaulted = 0usize;
    let is_default_str = |t: &str| {
        matches!(
            t,
            "string" | "string|null" | "Promise<string>" | "Promise<string|null>"
        )
    };
    let js_name_of: BTreeMap<&str, &str> = st
        .fns
        .iter()
        .map(|f| (f.unique_name.as_str(), f.js_name.as_str()))
        .collect();
    // An entry's `req` is injected by the host and typed by the schema contract
    // — drafting a `@param` for it would ask upstream for a line they must not
    // write (same rule as the `host_injected` bucket in the ticket).
    let entry_of: BTreeMap<&str, bool> = st
        .fns
        .iter()
        .map(|f| (f.unique_name.as_str(), f.is_entry))
        .collect();
    for (owner, info) in &res.fn_index {
        let anchor = info.params.first().copied().unwrap_or(info.ret);
        let a = &res.slots[anchor];
        let is_entry = entry_of.get(owner.as_str()).copied().unwrap_or(false);
        let mut body_weak = Vec::new();
        let mut sources_weak: BTreeSet<&'static str> = BTreeSet::new();
        // 1a: typed but undeclared parameters.
        for (j, &sidx) in info.params.iter().enumerate() {
            let s = &res.slots[sidx];
            if s.declared_raw.is_some() {
                continue;
            }
            // R29: `code` and the payload object are the platform signature —
            // the config owns them, so a draft would restate nothing.
            if entry_typed.contains(&sidx) {
                continue;
            }
            let Some(t) = ty_to_jsdoc(&solved[sidx]) else {
                continue;
            };
            let name = info.param_names.get(j).cloned().unwrap_or_default();
            if is_entry && name == "req" {
                continue;
            }
            if is_default_str(&t) {
                n_defaulted += 1;
                continue;
            }
            if approx_only(s) {
                body_weak.push(format!("@param {{{t}}} {name}"));
                sources_weak.insert("approx");
                n_param_weak += 1;
                continue;
            }
            *param_types.entry(t.clone()).or_default() += 1;
            n_param += 1;
        }
        // 1b: dotted members of this function's parameters. Cross-function
        // unique evidence is still a business question, so it goes with the
        // confirmation bucket rather than the determined one.
        if let Some(members) = dotted.get(owner) {
            for (path, t) in members {
                body_weak.push(format!("@param {{{t}}} {path}"));
                sources_weak.insert("cross-fn");
            }
        }
        // Return refill.
        let r = &res.slots[info.ret];
        if r.declared_raw.is_none() {
            if let Some(t) = ty_to_jsdoc(&solved[info.ret]) {
                let t = if info.is_async && !t.starts_with("Promise<") {
                    format!("Promise<{t}>")
                } else {
                    t
                };
                if is_default_str(&t) {
                    n_defaulted += 1;
                } else if approx_only(r) {
                    body_weak.push(format!("@returns {{{t}}}"));
                    sources_weak.insert("approx");
                    n_ret_weak += 1;
                } else {
                    *ret_types.entry(t.clone()).or_default() += 1;
                    n_ret += 1;
                }
            }
        }
        if body_weak.is_empty() {
            continue;
        }
        let file = a.file.clone();
        let line = a.line;
        let js = js_name_of
            .get(owner.as_str())
            .copied()
            .unwrap_or(owner.as_str())
            .to_string();
        if !body_weak.is_empty() {
            drafts_weak.push(Draft {
                file,
                line,
                js,
                sources: sources_weak,
                body: body_weak,
            });
        }
    }

    let mut md = String::new();
    md.push_str("# JSDoc 补注建议（自动草稿）\n\n");
    md.push_str(&format!("> 生成基线：{baseline}\n"));
    md.push_str("> 口径：R30 下未声明的槽按弱字符串 `Option<String>` 默认（参数读作 `Option<&str>`），入口签名（`code` / 载荷对象）由 `js2rust.toml` 给定、不进草稿（R29），**只列非 string 类型**。\n");
    md.push_str("> 分两类：**已确定**由直接代码证据定型，写不写不影响译码，只给类型分布；**需确认**只有近似证据（投影猜测，R22），要人拍板，逐条给可粘贴块。\n\n");
    md.push_str("## 0. 总量\n\n");
    md.push_str("| 类别 | 条数 |\n|---|---|\n");
    md.push_str(&format!(
        "| 参数 · 已确定（非 string、无声明） | {n_param} |\n| 参数 · 仅近似证据、需确认 | {n_param_weak} |\n| 返回 · 已确定（非 string、无声明） | {n_ret} |\n| 返回 · 仅近似证据、需确认 | {n_ret_weak} |\n| 按 R30 弱字符串默认（`string|null`）已覆盖、不再建议 | {n_defaulted} |\n| 点号式字段（跨函数唯一证据） | {dotted_ok} |\n| 点号式字段（同路径证据歧义，未生成） | {} |\n| 点号式字段（无任何证据，未生成） | {dotted_no_evidence} |\n\n",
        dotted_ambiguous.len()
    ));
    if !dotted_ambiguous.is_empty() {
        md.push_str("歧义路径（同名路径在别处出现不同类型，未生成建议；业务语义请自行确认）：\n\n");
        for p in dotted_ambiguous.iter().take(15) {
            md.push_str(&format!("- `{p}`\n"));
        }
        md.push('\n');
    }

    // §1 every suggestion whose evidence is an approximation only. These are
    // short and each one is a real question, so they keep the paste block.
    md.push_str(&format!(
        "## 1. 需确认（{} 条，仅近似证据）\n\n> 这些类型来自 D7 边界之上的投影猜测（R22：近似可填空、不指控）。要写进 JSDoc 就等于把猜测变成契约，请按业务语义确认后再粘贴。\n\n",
        n_param_weak + n_ret_weak
    ));
    if drafts_weak.is_empty() {
        md.push_str("（无）\n\n");
    } else {
        drafts_weak.sort_by(|a, b| a.file.cmp(&b.file).then(a.line.cmp(&b.line)));
        let mut cur_file = String::new();
        for d in &drafts_weak {
            if d.file != cur_file {
                md.push_str(&format!("### `{}`\n\n", d.file));
                cur_file = d.file.clone();
            }
            md.push_str(&format!(
                "#### `{}` (L{}) — 来源：{}\n\n```js\n/**\n",
                d.js,
                d.line,
                d.sources.iter().copied().collect::<Vec<_>>().join(", ")
            ));
            for line in &d.body {
                md.push_str(&format!(" * {line}\n"));
            }
            md.push_str(" */\n```\n\n");
        }
    }

    // §2 the determined bucket: the type distribution IS the message. The
    // per-function blocks were 500 copies of a dozen distinct lines, and the
    // per-function detail stays available in `sv_typing.json`
    // (`functions[].params[].ty` / `.ret`).
    md.push_str(&format!(
        "## 2. 已确定（{} 条，按类型汇总）\n\n> 推断已由直接代码证据定型；不写 JSDoc 不影响译码结果，写则起到“钉住契约”的作用。逐函数清单见 `sv_typing.json` 的 `functions[].params[].ty` 与 `functions[].ret`。\n\n",
        n_param + n_ret
    ));
    for (title, table) in [("参数", &param_types), ("返回", &ret_types)] {
        md.push_str(&format!(
            "### {title}\n\n| 类型 | 条数 | 声明写法 |\n|---|---|---|\n"
        ));
        let mut rows: Vec<(&String, &usize)> = table.iter().collect();
        rows.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
        for (t, n) in rows {
            let decl = if title == "参数" {
                format!("`@param {{{t}}} <name>`")
            } else {
                format!("`@returns {{{t}}}`")
            };
            md.push_str(&format!("| `{}` | {} | {} |\n", md_cell(t), n, decl));
        }
        md.push('\n');
    }

    // ---- §2 typedef matches ----
    // A constructed root (`const x = {}` filled field by field, still ⊥) whose
    // field set is (nearly) contained in a corpus typedef gets a `@type {Name}`
    // suggestion — the one-line declaration that types the whole root.
    let mut root_fields: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();
    for s in res.slots.iter() {
        if !matches!(s.role, crate::infer::typing::SlotRole::Field) {
            continue;
        }
        let Some((root, rest)) = s.name.split_once('.') else {
            continue;
        };
        let field = rest.split(['.', '[']).next().unwrap_or("");
        if field.is_empty() || root.is_empty() {
            continue;
        }
        root_fields
            .entry((s.owner.clone(), root.to_string()))
            .or_default()
            .insert(field.to_string());
    }
    let mut constructed: BTreeMap<(String, String), (String, u32)> = BTreeMap::new();
    for s in res.slots.iter() {
        if matches!(s.role, crate::infer::typing::SlotRole::Local) && s.source == "literal:object" {
            constructed.insert((s.owner.clone(), s.name.clone()), (s.file.clone(), s.line));
        }
    }
    struct TdMatch {
        file: String,
        line: u32,
        js: String,
        owner: String,
        root: String,
        td: String,
        covered: usize,
        total: usize,
    }
    let mut matches: Vec<TdMatch> = Vec::new();
    for ((owner, root), fields) in &root_fields {
        let Some((file, line)) = constructed.get(&(owner.clone(), root.clone())) else {
            continue;
        };
        if fields.is_empty() {
            continue;
        }
        let mut best: Option<(&str, usize)> = None;
        for (name, props) in typedefs {
            let covered = fields
                .iter()
                .filter(|f| props.contains_key(f.as_str()))
                .count();
            // ≥80 % of the root's fields are known to the typedef, and the
            // typedef is not narrower than the root.
            if covered * 5 < fields.len() * 4 || props.len() < fields.len() {
                continue;
            }
            match best {
                Some((_, c)) if c >= covered => {}
                _ => best = Some((name.as_str(), covered)),
            }
        }
        if let Some((name, covered)) = best {
            matches.push(TdMatch {
                file: file.clone(),
                line: *line,
                js: js_name_of
                    .get(owner.as_str())
                    .copied()
                    .unwrap_or(owner.as_str())
                    .to_string(),
                owner: owner.clone(),
                root: root.clone(),
                td: name.to_string(),
                covered,
                total: fields.len(),
            });
        }
    }
    matches.sort_by(|a, b| a.file.cmp(&b.file).then(a.line.cmp(&b.line)));
    md.push_str(&format!(
        "## 3. typedef 匹配注入审计（R26 已生效 {} 条）\n\n构造型根（`const x = {{}}` 后逐字段填充）的字段集与语料 typedef 高度重合（≥80% 且字典不窄于根）时，R26 已**自动**将字典字段类型注入其 ⊥ 字段槽（近似级、可让位真实证据）——本表是**已生效清单**，不是待办；对应根上的 `@type` 注解（A2 轨 17 处）与注入同源，无需再补。\n\n",
        matches.len()
    ));
    if matches.is_empty() {
        md.push_str("（无匹配）\n\n");
    } else {
        md.push_str(
            "| # | 位置 | 函数 | 根 | 已注入字典 | 字段命中 |\n|---|---|---|---|---|---|\n",
        );
        for (i, m) in matches.iter().enumerate() {
            md.push_str(&format!(
                "| {} | `{}:{}` | `{}` | `{}` | `@type {{{}}}` | {}/{} |\n",
                i + 1,
                m.file,
                m.line,
                m.js,
                m.root,
                m.td,
                m.covered,
                m.total
            ));
        }
        md.push('\n');
    }

    // ---- §2.1 candidate clusters ----
    // The remaining constructed roots (NOT matched by §2, injection forbidden
    // below the coverage threshold) cluster by FIELD SET: one row per distinct
    // set, with the nearest typedefs as candidates for upstream to confirm —
    // a decision list, never an automatic fill (no dictionary expansion).
    let matched_keys: BTreeSet<String> = matches
        .iter()
        .map(|m| format!("{}::{}", m.owner, m.root))
        .collect();
    let mut clusters: BTreeMap<BTreeSet<String>, Vec<String>> = BTreeMap::new();
    for ((owner, root), fields) in &root_fields {
        if !constructed.contains_key(&(owner.clone(), root.clone())) || fields.len() < 2 {
            continue;
        }
        // Numeric keys (`x[100] = …` label tables) are Map territory (C1),
        // never typedef fields — drop them before clustering.
        let keys: BTreeSet<&String> = fields
            .iter()
            .filter(|f| !f.chars().next().is_some_and(|c| c.is_ascii_digit()))
            .collect();
        if keys.len() < 2 {
            continue;
        }
        let owned: BTreeSet<String> = keys.into_iter().cloned().collect();
        clusters
            .entry(owned)
            .or_default()
            .push(format!("{owner}::{root}"));
    }
    // Drop the sets that §2 already matched (one of the cluster's members may
    // appear there; keep the clusters where NO member is a §2 match).
    let mut rows: Vec<(&BTreeSet<String>, &Vec<String>)> = clusters
        .iter()
        .filter(|(_, members)| members.iter().all(|m| !matched_keys.contains(m)))
        .collect();
    rows.sort_by_key(|a| std::cmp::Reverse(a.1.len()));
    md.push_str(&format!(
        "### 3.1 候选 `@type` 清单（未匹配构造型根，按字段集聚类 {} 组）\n\n这些根的字段集覆盖不足 80%（无自动注入资格）；列最近的 typedef 供上游确认，确认后补一行 `@type {{Name}}` 即整根定型。**推断类型**取首成员求解值（可直接作为 `@property` 草稿）；仅近似/弱字符串的字段标 `?`，需业务定真型。聚类同字段集为一行，按根数降序，取前 30 组。\n\n",
        rows.len()
    ));
    md.push_str(
        "| # | 字段集（根数） | 最近 typedef（覆盖） | 推断类型草稿 |\n|---|---|---|---|\n",
    );
    for (i, (fields, members)) in rows.iter().take(30).enumerate() {
        let mut cand: Vec<(usize, &String, usize)> = typedefs
            .iter()
            .map(|(name, props)| {
                (
                    fields
                        .iter()
                        .filter(|f| props.contains_key(f.as_str()))
                        .count(),
                    name,
                    props.len(),
                )
            })
            .filter(|(c, _, _)| *c > 0)
            .collect();
        cand.sort_by_key(|(c, _, _)| std::cmp::Reverse(*c));
        let cand_txt = if cand.is_empty() {
            "（无近似，需声明新 typedef）".to_string()
        } else {
            cand.iter()
                .take(2)
                .map(|(c, name, _)| format!("`{}` {}/{}", name, c, fields.len()))
                .collect::<Vec<_>>()
                .join("；")
        };
        let fs = fields.iter().cloned().collect::<Vec<_>>().join(", ");
        // Inferred field types from the FIRST member's solved field slots —
        // paste-ready @property drafts for upstream confirmation. A field
        // whose slot is missing or fell to the weak string carries a `?`
        // (the inference had no real opinion).
        let (m_owner, m_root) = members[0].split_once("::").unwrap_or(("", ""));
        let mut draft: Vec<String> = Vec::new();
        for f in fields.iter().take(8) {
            let path = format!("{m_root}.{f}");
            let ty = res
                .slots
                .iter()
                .position(|s| {
                    s.owner == m_owner
                        && matches!(s.role, crate::infer::typing::SlotRole::Field)
                        && s.name == path
                })
                .and_then(|i| ty_to_jsdoc(&solved[i]))
                .filter(|t| t != "string" && t != "string|null")
                .unwrap_or_else(|| "?".to_string());
            draft.push(format!("{f}:{ty}"));
        }
        if fields.len() > 8 {
            draft.push(format!("…(+{})", fields.len() - 8));
        }
        md.push_str(&format!(
            "| {} | `{}`（{}） | {} | `{}` |\n",
            i + 1,
            clip(&fs, 70),
            clip(&members[0], 60),
            cand_txt,
            clip(&draft.join(", "), 90)
        ));
    }
    md.push('\n');

    md
}
