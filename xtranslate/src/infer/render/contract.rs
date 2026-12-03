//! Contract section of the repair ticket. Pure move out of `sv_typing.rs` (Q1b-4); behaviour frozen.

use super::common::*;
use crate::infer::typing;
use std::collections::{BTreeMap, BTreeSet};

/// P5: the contract declaration section of the ticket (section 4). Everything
/// still ⊥ whose only honest source is OUTSIDE the corpus — gateway response
/// fields, host library returns and entry-injected parameters — folded into
/// one row per contract, so each is declared ONCE. Generated from the same
/// slot graph the other artifacts read (no second truth).
///
/// The platform/host owner is the same person as the corpus owner, so this is
/// a section of the repair ticket, not a separate deliverable.
///
/// `使用位置` names the reading function with its `file:line`, which is
/// enough to find every call site by the function name.
pub(crate) fn render_contract_section(
    res: &crate::infer::engine::InferResult,
    solved: &[typing::Ty],
    st: &js2rust::symbol_table::SymbolTable,
    dynamic: &std::collections::HashSet<String>,
) -> (String, usize) {
    use crate::infer::typing::{SlotRole, Ty};

    let js_name_of: BTreeMap<&str, &str> = st
        .fns
        .iter()
        .map(|f| (f.unique_name.as_str(), f.js_name.as_str()))
        .collect();
    let site_of = |s: &crate::infer::typing::Slot| -> String {
        format!(
            "`{}:{}` `{}`",
            s.file,
            s.line,
            js_name_of
                .get(s.owner.as_str())
                .copied()
                .unwrap_or(&s.owner)
        )
    };

    // Host-sourced roots: owner -> (local name -> callee). A corpus callee is
    // typed by its own signature (not a platform contract) unless the whole
    // function is a D7 boundary — those keep an opaque ret even when corpus.
    let mut host_roots: BTreeMap<&str, BTreeMap<&str, &str>> = BTreeMap::new();
    for s in &res.slots {
        if !matches!(s.role, SlotRole::Local) {
            continue;
        }
        if let Some(callee) = s
            .source
            .strip_prefix("await:")
            .or_else(|| s.source.strip_prefix("call:"))
        {
            if res.fn_index.contains_key(callee) && !dynamic.contains(&s.owner) {
                continue;
            }
            host_roots
                .entry(s.owner.as_str())
                .or_default()
                .insert(s.name.as_str(), callee);
        }
    }

    /// A field tail aggregated across every reader of one callee.
    #[derive(Default)]
    struct FieldAgg {
        ty: BTreeSet<String>,
        sites: BTreeSet<String>,
        undet: usize,
    }
    // callee -> field tail -> aggregate.
    let mut contract: BTreeMap<String, BTreeMap<String, FieldAgg>> = BTreeMap::new();
    for (i, s) in res.slots.iter().enumerate() {
        if !matches!(s.role, SlotRole::Field) {
            continue;
        }
        let Some((root, tail)) = s.name.split_once('.') else {
            continue;
        };
        let Some(roots_map) = host_roots.get(s.owner.as_str()) else {
            continue;
        };
        let Some(callee) = roots_map.get(root) else {
            continue;
        };
        let entry = contract
            .entry(callee.to_string())
            .or_default()
            .entry(tail.to_string())
            .or_default();
        entry.sites.insert(site_of(s));
        match &solved[i] {
            Ty::Unknown => entry.undet += 1,
            // The cross-site-consistent type is the REFERENCE upstream can
            // confirm in one line (both count and display).
            t => {
                entry.ty.insert(format!("{t}"));
            }
        }
    }

    // Entry-injected parameters: one row per (file, function, param). Host keys
    // (`req`) and dispatch args (`code`…) alike — roots' host_contract.
    let mut entry_params: BTreeMap<String, BTreeMap<(u64, String), Vec<String>>> = BTreeMap::new();
    for (i, s) in res.slots.iter().enumerate() {
        let is_entry = res
            .fn_index
            .get(&s.owner)
            .map(|f| f.is_entry)
            .unwrap_or(false);
        if matches!(s.role, SlotRole::Param(_)) && is_entry && matches!(solved[i], Ty::Unknown) {
            let js = js_name_of
                .get(s.owner.as_str())
                .copied()
                .unwrap_or(&s.owner);
            entry_params
                .entry(s.file.clone())
                .or_default()
                .entry((u64::from(s.line), js.to_string()))
                .or_default()
                .push(s.name.clone());
        }
    }

    let n_fields: usize = contract
        .values()
        .map(|m| m.values().map(|a| a.undet).sum::<usize>())
        .sum();
    let n_entry: usize = entry_params
        .values()
        .flat_map(|m| m.values())
        .map(|v| v.len())
        .sum();
    let mut md = String::new();
    // Nothing to declare anywhere: the chapter is not a work list at all, so it
    // is omitted (the header line still reports the zero).
    if n_fields == 0 && n_entry == 0 {
        return (md, 0);
    }

    md.push_str("\n## 契约声明（语料侧改 JSDoc 无效）\n\n");
    md.push_str("> 这些槽在语料里**没有可写的地方**，只能由网关/宿主侧声明。\n");
    if n_fields > 0 {
        md.push_str(&format!(
            "\n### 网关 / 宿主响应字段（需声明 {n_fields} 条）\n\n"
        ));
    }
    let mut cals: Vec<(&String, &BTreeMap<String, FieldAgg>)> = contract.iter().collect();
    cals.sort_by(|a, b| {
        let au: usize = a.1.values().map(|x| x.undet).sum();
        let bu: usize = b.1.values().map(|x| x.undet).sum();
        bu.cmp(&au).then(a.0.cmp(b.0))
    });
    // Only the callees that actually owe a declaration are listed.
    if n_fields > 0 {
        let n_done = cals
            .iter()
            .filter(|c| c.1.values().all(|a| a.undet == 0))
            .count();
        if n_done > 0 {
            md.push_str(&format!(
                "共 {} 个网关/宿主对象，其中 {n_done} 个字段全部已定型、免声明；以下只列需声明的。\n\n",
                cals.len()
            ));
        }
    }
    for (callee, fields) in &cals {
        let undet: usize = fields.values().map(|a| a.undet).sum();
        // The platform gateways are corpus WRAPPERS in js/async.js
        // (`golang`, `load`, `funcScript`…) whose ret is opaque — the real
        // contract sits behind them. The KNOWN GATEWays keep the gateway
        // label; every OTHER same-name corpus fn (`getMsg`, `payDetail`…) is
        // instead an upstream `@returns` on its own declaration.
        let corpus_fn = st.fns.iter().any(|f| f.js_name == **callee);
        let origin = if **callee == "JSON.parse" {
            "动态 JSON（`JSON.parse` 结果）"
        } else if super::super::TRANSPORT_FNS.contains(&callee.as_str()) {
            "平台网关/宿主响应"
        } else if corpus_fn {
            "语料函数（D7 边界，补 `@returns` 及字段类型）"
        } else if callee.starts_with("eop") {
            "EOP 接口响应"
        } else {
            "宿主库/未知来源响应"
        };
        if undet == 0 {
            // Fully typed by cross-site evidence — not a work item.
            continue;
        }
        let typed = fields.values().filter(|a| a.undet == 0).count();
        let sites: usize = fields.values().map(|a| a.sites.len()).sum();
        md.push_str(&format!(
            "#### `{callee}`（{origin} · 需声明 {undet} 条 · 已定型 {typed} 条免声明 · 读取位置共 {sites} 处）\n\n"
        ));
        md.push_str("| 响应字段 | 参考类型（部分站点已知） | 使用位置 |\n|---|---|---|\n");
        for (tail, agg) in fields.iter() {
            if agg.undet == 0 {
                continue;
            }
            let ty = if agg.ty.is_empty() {
                "—".to_string()
            } else {
                agg.ty.iter().cloned().collect::<Vec<_>>().join(" ⊔ ")
            };
            let site_list: Vec<String> = agg.sites.iter().take(3).cloned().collect();
            let more = if agg.sites.len() > 3 {
                format!(" 等 {}", agg.sites.len())
            } else {
                String::new()
            };
            md.push_str(&format!(
                "| `.{tail}` | {} | {}{more} |\n",
                md_cell(&ty),
                site_list.join("；"),
            ));
        }
        md.push('\n');
    }

    if n_entry > 0 {
        md.push_str(&format!(
            "\n### 入口参数（{n_entry} 条，宿主按 `文件:行` 一次给出参数表）\n\n| 位置 | 函数 | 待声明参数 |\n|---|---|---|\n"
        ));
        for (file, fns) in &entry_params {
            for ((line, js), params) in fns {
                md.push_str(&format!(
                    "| `{file}:{line}` | `{js}` | {} |\n",
                    params
                        .iter()
                        .map(|p| format!("`{p}`"))
                        .collect::<Vec<_>>()
                        .join("、")
                ));
            }
        }
        md.push('\n');
    }
    (md, n_fields + n_entry)
}
