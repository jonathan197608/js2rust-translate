//! Repair ticket rendering (the per-family item lists). Pure move out of `sv_typing.rs` (Q1b-4); behaviour frozen.

use super::common::*;
use std::collections::BTreeMap;

pub(crate) fn render_ticket(
    cf: &serde_json::Value,
    undet: &serde_json::Value,
    corpus: &std::path::Path,
    baseline: &str,
    contract_section: &str,
    // Rows the contract chapter will ask upstream to declare (gateway fields
    // plus entry parameters). A zero drops the chapter from the header list.
    n_contract: usize,
) -> String {
    let mut items: Vec<TicketItem> = Vec::new();

    for v in cf
        .get("value_conflicts")
        .and_then(|x| x.as_array())
        .map(|a| a.as_slice())
        .unwrap_or(&[])
    {
        items.push(TicketItem {
            label: "值冲突",
            file: jstring(v, "file"),
            line: v.get("line").and_then(|x| x.as_u64()).unwrap_or(0),
            fn_name: display_fn(v),
            detail: jstring(v, "detail"),
            members: jstrings(v, "members"),
            names: jstrings(v, "member_names"),
            evidence: jstrings(v, "evidence"),
        });
    }
    // Declared unions are NOT repair items; they get their own audit section.
    for v in cf
        .get("jsdoc_mismatch")
        .and_then(|x| x.as_array())
        .map(|a| a.as_slice())
        .unwrap_or(&[])
    {
        let mut detail = format!(
            "声明 {}，推断 {}",
            jstring(v, "declared"),
            jstring(v, "inferred")
        );
        let uncovered = jstrings(v, "uncovered");
        if !uncovered.is_empty() {
            detail.push_str(&format!(
                "；声明未覆盖的证据类型：{}（把它补进声明即可）",
                uncovered.join(" / ")
            ));
        }
        items.push(TicketItem {
            label: "JSDoc 不符",
            file: jstring(v, "file"),
            line: v.get("line").and_then(|x| x.as_u64()).unwrap_or(0),
            fn_name: display_fn(v),
            detail,
            members: Vec::new(),
            names: Vec::new(),
            evidence: jstrings(v, "evidence"),
        });
    }
    let param_variants = cf
        .get("param_variants")
        .and_then(|x| x.as_array())
        .map(|a| a.len())
        .unwrap_or(0);

    let count = |l: &str| items.iter().filter(|i| i.label == l).count();
    let n_sentinels = cf
        .get("code_sentinels")
        .and_then(|x| x.as_array())
        .map(|a| a.len())
        .unwrap_or(0);

    // One summary line instead of the old stats table: counts only.
    let n_path_conflicts = cf
        .get("path_conflicts")
        .and_then(|x| x.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let n_jsdoc_unions = cf
        .get("jsdoc_unions")
        .and_then(|x| x.as_array())
        .map(|a| a.len())
        .unwrap_or(0);

    // Only actionable items are listed. Empty categories, the "nothing to
    // declare" census and the R41 note are NOT sections any more: a ticket is
    // a work list, so a zero shows up in the header line and nowhere else.
    let n_code = items.len() + param_variants + n_path_conflicts;
    let mut chapters: Vec<String> = Vec::new();
    if n_code > 0 {
        chapters.push("代码整改".to_string());
    }
    if n_jsdoc_unions > 0 {
        chapters.push("JSDoc 联合不合规".to_string());
    }
    if n_sentinels > 0 {
        chapters.push("哨兵确认".to_string());
    }
    if n_contract > 0 {
        chapters.push("契约声明".to_string());
    }
    let chapters = if chapters.is_empty() {
        "无".to_string()
    } else {
        chapters.join(" / ")
    };
    // Counts only for what actually needs work: a zero category is not printed.
    let mut todo: Vec<String> = Vec::new();
    if n_code > 0 {
        let mut kinds: Vec<String> = Vec::new();
        if count("值冲突") > 0 {
            kinds.push(format!("值冲突 {}", count("值冲突")));
        }
        if count("JSDoc 不符") > 0 {
            kinds.push(format!("JSDoc 不符 {}", count("JSDoc 不符")));
        }
        if param_variants > 0 {
            kinds.push(format!("参数调用点不一 {param_variants}"));
        }
        if n_path_conflicts > 0 {
            kinds.push(format!("跨函数路径冲突 {n_path_conflicts}"));
        }
        todo.push(format!("代码整改 {n_code} 条（{}）", kinds.join(" / ")));
    }
    if n_jsdoc_unions > 0 {
        todo.push(format!("JSDoc 联合不合规 {n_jsdoc_unions} 条"));
    }
    if n_sentinels > 0 {
        todo.push(format!("哨兵待确认 {n_sentinels} 条"));
    }
    if n_contract > 0 {
        todo.push(format!("契约声明 {n_contract} 条"));
    }
    let todo = if todo.is_empty() {
        "无待整改项".to_string()
    } else {
        todo.join(" / ")
    };

    let mut md = String::new();
    md.push_str("# 语料整改工单（静态类型 phase-1）\n\n");
    md.push_str(
        "> 由 `sv-typing --stage b --ticket-out` 自动生成，数据源为该次推断的 `corpus_fixes`。\n",
    );
    md.push_str("> 定位口径：`文件:行` 指向函数声明行（1-based）。\n");
    md.push_str(&format!("> 生成基线：{baseline}\n"));

    md.push_str(&format!(
        "> 待整改：{todo}。\n> 只列需要整改的条目；未标注类型的槽按弱字符串默认 `Option<&str>` / `Option<String>`（R41），入口签名由 `js2rust.toml` 给定、不进契约清单（R42），联合只接受 `T|null`（R38）。\n> 章节：{chapters}。\n\n"
    ));

    if n_code > 0 {
        md.push_str("## 代码整改（值冲突 / JSDoc 不符 / 参数调用点不一 / 跨函数路径冲突）\n\n");
        md.push_str("> **值冲突**：同一变量/返回位在同一函数内被赋了两种类型，且 JSDoc 声明无法容纳——按调用方契约选定一种，改另一侧。\n");
        md.push_str("> **JSDoc 不符**：声明与实现矛盾——以调用方实际用法为准，改声明或改实现。\n\n");
    }

    // Group by file, then line, so one location with two views is one entry.
    let mut groups: BTreeMap<(String, u64), Vec<&TicketItem>> = BTreeMap::new();
    for it in &items {
        groups
            .entry((it.file.clone(), it.line))
            .or_default()
            .push(it);
    }

    let mut cur_file = String::new();
    for ((file, line), group) in &groups {
        if *file != cur_file {
            md.push_str(&format!("### `{file}`\n\n"));
            cur_file = file.clone();
        }
        let labels: Vec<&str> = {
            let mut v: Vec<&str> = group.iter().map(|i| i.label).collect();
            v.dedup();
            v
        };
        md.push_str(&format!(
            "#### L{line} `{}` — {}\n\n",
            group[0].fn_name,
            labels.join(" / ")
        ));
        for it in group {
            md.push_str(&format!("- **{}**：{}\n", it.label, md_cell(&it.detail)));
            if !it.members.is_empty() {
                md.push_str(&format!("  - 槽：{}\n", it.members.join(", ")));
            }
            if !it.evidence.is_empty() {
                let ev: Vec<String> = it.evidence.iter().take(4).map(|e| clip(e, 120)).collect();
                md.push_str(&format!("  - 证据：{}\n", ev.join("；")));
            }
        }
        // Only the problem lines, not the whole body: a field conflict lists
        // every line mentioning the field, a return conflict its `return`
        // statements, a parameter/local conflict the lines using that name.
        let hits = problem_lines(
            corpus,
            &group[0].file,
            group[0].line,
            &group[0].names,
            &group[0].members,
        );
        if !hits.is_empty() {
            let what = match field_name_of(&group[0].names) {
                Some(f) => format!("字段 `{f}` 的出现行"),
                None => "问题所在行".to_string(),
            };
            md.push_str(&format!("**{what}**（共 {} 处）\n\n```js\n", hits.len()));
            for (l, text) in &hits {
                md.push_str(&format!("{l:>4} | {}\n", clip(text, 110)));
            }
            md.push_str("```\n\n");
        }
        // The per-item advice was the same two sentences for every entry; it
        // now lives once in the section header, so entries end here.
        md.push('\n');
    }

    // Cross-function path conflicts (D4/D5): inside ONE data source (roots
    // linked by call arguments / value flows), the same member path carries
    // two different types. Not attachable to one file, so they follow the
    // per-file entries as one flat table — a defect the per-slot conflict scan
    // cannot see (each site is fine in isolation). A same-named path in an
    // unrelated source is a different value and never listed.
    if n_path_conflicts > 0 {
        md.push_str(&format!(
            "### 跨函数同路径冲突（共 {n_path_conflicts} 条）\n\n"
        ));
        md.push_str(
            "> 同一数据源（经调用实参/取值流相连）内的成员路径出现两种类型（D4/D5 属语料缺陷）：确认该对象的真实字段类型后按声明定型。\n\n",
        );
        md.push_str("| 路径 | 冲突类型与出现位置 |\n|---|---|\n");
        for p in cf
            .get("path_conflicts")
            .and_then(|x| x.as_array())
            .map(|a| a.as_slice())
            .unwrap_or(&[])
        {
            let sites: Vec<String> = p
                .get("sites")
                .and_then(|x| x.as_array())
                .map(|a| {
                    a.iter()
                        .map(|s| {
                            format!(
                                "`{}` @`{}:{}` `{}`",
                                jstring(s, "ty"),
                                jstring(s, "file"),
                                s.get("line").and_then(|x| x.as_u64()).unwrap_or(0),
                                jstring(s, "js_name")
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            md.push_str(&format!(
                "| `{}` | {} |\n",
                md_cell(&jstring(p, "path")),
                sites.join("；")
            ));
        }
        md.push('\n');
    }

    // Param call-site variants (`arg_mismatch` / `polymorphic_param`): one
    // parameter, two provable types from different call sites. The business
    // allows no variants, so it is a repair item; it cannot be pinned to one
    // line, so it follows the per-file entries as a flat table exactly like
    // the cross-function path conflicts. Counted in the header, so it MUST be
    // listed here too — a count with no rows is an unactionable ticket.
    let param_variants_list: Vec<serde_json::Value> = cf
        .get("param_variants")
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default();
    if !param_variants_list.is_empty() {
        md.push_str(&format!(
            "### 参数调用点不一（共 {} 条）\n\n",
            param_variants_list.len()
        ));
        md.push_str(
            "> 同一参数在不同调用点收到不同类型，语料没有变体语义：按调用方实际用法定成一种，改另一侧的调用实参（声明已由 JSDoc / 代码证据确定时，`kinds` 即冲突两方）。\n\n",
        );
        md.push_str("| 函数 | 参数 | 各调用点类型 |\n|---|---|---|\n");
        for v in &param_variants_list {
            let sites: Vec<String> = v
                .get("sites")
                .and_then(|x| x.as_array())
                .map(|a| {
                    a.iter()
                        .map(|s| format!("`{}` @`{}`", jstring(s, "ty"), jstring(s, "at")))
                        .collect()
                })
                .unwrap_or_default();
            md.push_str(&format!(
                "| `{}` | `{}` | {} |\n",
                display_fn(v),
                jstring(v, "param"),
                sites.join("；")
            ));
        }
        md.push('\n');
    }

    // R38: a union declaration is legal ONLY as `T|null` (read as Option<T>).
    // The rest are JSDoc SHAPE defects with a mechanical fix, so they get their
    // own section instead of inflating the type-mismatch list.
    let jsdoc_unions: Vec<serde_json::Value> = cf
        .get("jsdoc_unions")
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default();
    if !jsdoc_unions.is_empty() {
        md.push_str(&format!(
            "## JSDoc 联合不合规（共 {} 条，仅允许 `T|null`）\n\n",
            jsdoc_unions.len()
        ));
        md.push_str(
            "> 类型只有两种合法写法：单一类型，或 `T|null`（合并为 `Option<T>`）。`T|boolean`、`number|string` 这类多类型联合一律整改：按调用方实际语义收成单一类型，确实可缺的写成 `T|null`。\n\n",
        );
        md.push_str("| # | 位置 | 函数 | 现声明 |\n|---|---|---|---|\n");
        for (i, v) in jsdoc_unions.iter().enumerate() {
            md.push_str(&format!(
                "| {} | `{}:{}` | `{}` | `{}` |\n",
                i + 1,
                jstring(v, "file"),
                v.get("line").and_then(|x| x.as_u64()).unwrap_or(0),
                jstring(v, "js_name"),
                md_cell(&jstring(v, "raw"))
            ));
        }
        md.push('\n');
    }

    // D3: `bool` beside one other arm, produced by the CODE only, is the
    // value-or-false idiom — neither the lattice nor the defect list decides
    // for upstream; it is audited, never counted as a repair item.
    let sentinels: Vec<serde_json::Value> = cf
        .get("code_sentinels")
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default();
    // Slots nothing in the code can type: the corpus must declare them. Under
    // R41 only host-injected entry parameters survive, and those live in the
    // contract chapter (entry parameter table).
    // so this list is normally empty and its section disappears.
    let empty: Vec<serde_json::Value> = Vec::new();
    let undet_all: &Vec<serde_json::Value> = undet
        .get("items")
        .and_then(|x| x.as_array())
        .unwrap_or(&empty);
    let needs: Vec<&serde_json::Value> = undet_all
        .iter()
        .filter(|v| jstring(v, "kind") == "needs_jsdoc")
        .filter(|v| {
            !v.get("host_injected")
                .and_then(|x| x.as_bool())
                .unwrap_or(false)
        })
        .filter(|v| jstring(v, "role") != "field")
        .collect();
    // Host-injected entry parameters are CONTRACT items (they live in the
    // 「契约声明」 chapter), never inference gaps: R41 leaves them ⊥ by design,
    // so counting them here would report our own rule as a defect. Measured:
    // the 55 that used to be typed by the ⑥ fallback are all entry params.
    let review: Vec<&serde_json::Value> = undet_all
        .iter()
        .filter(|v| jstring(v, "kind") == "review")
        .filter(|v| {
            !v.get("host_injected")
                .and_then(|x| x.as_bool())
                .unwrap_or(false)
        })
        .collect();

    // §3 exists only when it holds an upstream action: a sentinel to confirm, a
    // slot to declare, or a declaration the inference side cannot read yet.
    if !sentinels.is_empty() || !needs.is_empty() || !review.is_empty() {
        md.push_str("\n## 待确认与补声明\n\n");
        md.push_str("> R41：未标注类型的槽按弱字符串默认 `Option<&str>` / `Option<String>`，只有**非 string 类型**才需要写 JSDoc；入口参数由工单「契约声明」的入口参数表负责，不在此列。\n\n");

        if !sentinels.is_empty() {
            md.push_str(&format!(
                "### 代码哨兵疑似（{} 条，需上游确认）\n\n",
                sentinels.len()
            ));
            md.push_str("> `return flag && value` 类形态只由代码证据产生、无 JSDoc 声明承接：可能是有意为之的 Option 语义（D3），也可能是返回值不一致的真实缺陷——不由工具裁决。确认为 Option 后建议补 `@returns {T|null}`；确认是缺陷则统一实现形态。\n\n");
            md.push_str("| # | 位置 | 函数 | 证据 |\n|---|---|---|---|\n");
            for (i, s) in sentinels.iter().enumerate() {
                md.push_str(&format!(
                    "| {} | `{}:{}` | `{}` | {} |\n",
                    i + 1,
                    jstring(s, "file"),
                    s.get("line").and_then(|x| x.as_u64()).unwrap_or(0),
                    display_fn(s),
                    md_cell(&clip(&jstring(s, "detail"), 90))
                ));
            }
            md.push('\n');
        }

        if !needs.is_empty() {
            md.push_str(&format!("### 需补 JSDoc（{} 条）\n\n", needs.len()));
            let mut by_file: BTreeMap<String, Vec<&serde_json::Value>> = BTreeMap::new();
            for v in &needs {
                by_file.entry(jstring(v, "file")).or_default().push(v);
            }
            for (file, rows) in &by_file {
                md.push_str(&format!(
                    "#### `{file}`\n\n| 位置 | 函数 | 角色 | 名称 | 建议 |\n|---|---|---|---|---|\n"
                ));
                for v in rows {
                    let role = jstring(v, "role");
                    let name = jstring(v, "name");
                    let advice = match role.as_str() {
                        "ret" => "补 `@returns {T}`".to_string(),
                        // A mutable module binding is emitted as
                        // `Arc<Mutex<T>>`: the declaration names the INNER
                        // type, usage narrows it.
                        "global" => "补 `@type {T}`（定型后发射为 `Arc<Mutex<T>>`）".to_string(),
                        _ => format!("补 `@param {{T}} {name}`"),
                    };
                    md.push_str(&format!(
                        "| `{}` | `{}` | {} | `{}` | {} |\n",
                        v.get("line").and_then(|x| x.as_u64()).unwrap_or(0),
                        jstring(v, "owner"),
                        role,
                        md_cell(&name),
                        md_cell(&advice)
                    ));
                }
                md.push('\n');
            }
        }

        if !review.is_empty() {
            md.push_str(&format!(
                "### 推断侧待支持（{} 条，非语料问题）\n\n",
                review.len()
            ));
            md.push_str("| 位置 | 函数 | 角色 | 声明 | 说明 |\n|---|---|---|---|---|\n");
            for v in &review {
                md.push_str(&format!(
                    "| `{}` | `{}` | {} | `{}` | 声明存在但当前无法解析，待推断侧支持 |\n",
                    v.get("line").and_then(|x| x.as_u64()).unwrap_or(0),
                    jstring(v, "owner"),
                    jstring(v, "role"),
                    md_cell(&jstring(v, "declared"))
                ));
            }
            md.push('\n');
        }
    }
    md.push_str(contract_section);
    md
}
