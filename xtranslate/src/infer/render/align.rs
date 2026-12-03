//! S1 type-alignment report (corpus shapes vs projection structs). Pure move out of `sv_typing.rs` (Q1b-4); behaviour frozen.

use super::common::*;
use crate::infer::typing;

/// S1: render the corpus-shape ↔ projection-struct alignment table. Ruling:
/// inference first, projection supplements, conflicts are REPORTED (never a
/// silent subset pick).
pub(crate) fn render_align(
    rep: &super::super::align::Report,
    baseline: &str,
    res: &crate::infer::engine::InferResult,
    solved: &[typing::Ty],
) -> String {
    use crate::infer::align::Verdict;

    let mut md = String::new();
    md.push_str("# 类型对齐报告（S1：推断形状 ↔ 投影 struct）\n\n");
    md.push_str("> 由 `sv-typing --stage b --align-out` 自动生成，数据源与工单同一次推断。\n");
    md.push_str(&format!("> 生成基线：{baseline}\n"));
    md.push_str("> 规则：推断优先、投影作为补充、冲突告警（fail-closed，不静默选边）。\n");
    md.push_str("> 口径：形状注册表按 canonical 归并后判定；配对证据只有两类——本文件投影 root 的 exact 路径解析、以及槽上已定型为投影名的局部（`await load` 类）。\n\n");

    // -- 0. summary ------------------------------------------------------
    let n_total = res.structs.len();
    let mut n_aligned = 0;
    let mut n_conflict = 0;
    let mut n_new = 0;
    let mut n_join_open = 0;
    let mut n_join_mapped = 0;
    let mut conflict_rows: Vec<(String, Option<String>, Verdict, Vec<String>)> = Vec::new();
    let mut align_rows: Vec<(String, String, Vec<String>)> = Vec::new();
    let mut join_rows: Vec<(String, Option<String>)> = Vec::new();
    for (name, (v, p, w)) in &rep.shapes {
        match v {
            Verdict::Aligned => {
                n_aligned += 1;
                if let Some(pn) = p {
                    align_rows.push((name.clone(), pn.clone(), w.clone()));
                }
            }
            Verdict::Conflict(_) => {
                n_conflict += 1;
                conflict_rows.push((name.clone(), p.clone(), v.clone(), w.clone()));
            }
            Verdict::New => n_new += 1,
            Verdict::Join(true) => {
                n_join_mapped += 1;
                if let Some(pn) = p {
                    join_rows.push((name.clone(), Some(pn.clone())));
                }
            }
            Verdict::Join(false) => {
                n_join_open += 1;
                join_rows.push((name.clone(), None));
            }
        }
    }

    md.push_str("## 0. 汇总\n\n");
    md.push_str(&format!(
        "| 类别 | 形状数 | 说明 |\n|---|---|---|\n| 投影 native（注入带入） | {} | 名字即投影 struct，无需配对 |\n| 对齐（映射到投影名） | {} | 推断字段 ⊆ 投影字段，投影补充字段 |\n| 冲突（按推断保留 + 告警） | {} | 推断字段超出投影，见 §1 |\n| 新建（无投影对应） | {} | 发射侧按推断形状新建 |\n| join 工件—已映射 | {} | `S_u_*` 并集被唯一投影覆盖 |\n| join 工件—展开跟进 | {} | 随其成员的判定落地 |\n",
        rep.native, n_aligned, n_conflict, n_new, n_join_mapped, n_join_open
    ));
    md.push_str(&format!(
        "注册表合计：{}（native {} + 推断形状 {}）\n\n",
        n_total,
        rep.native,
        rep.shapes.len()
    ));
    md.push_str("solved 槽引用（`Obj(S_…)` 按判定分族，即发射侧消费面）：\n\n");
    md.push_str("| 族 | 槽数 |\n|---|---|\n");
    for (k, v) in &rep.slot_refs {
        md.push_str(&format!("| {k} | {v} |\n"));
    }
    md.push('\n');

    // -- 1. conflicts ----------------------------------------------------
    md.push_str("## 1. 冲突告警（推断形状携带投影没有的字段）\n\n");
    md.push_str("> 推断优先：这些形状按推断字段集保留（发射新建），冲突不静默选边。\n");
    md.push_str("> 成因可能有两种，请逐条核对：① schema 选择集确实没选该字段（以语料实际访问为准补充选择集）；② **同文件多份选择集**——投影按文件名唯一化 root，函数级选择集对不上（实证：`routes/92.js` 有 L41/L169 两份查询，`handle` 各选不同子集）。成因②属推断侧待支持（函数级投影 root），不是 schema 整改。\n\n");
    if conflict_rows.is_empty() {
        md.push_str("（无）\n\n");
    } else {
        md.push_str(
            "| 推断形状 | 投影 struct（首证人） | 投影缺字段 | 证人 |\n|---|---|---|---|\n",
        );
        for (name, p, v, w) in &conflict_rows {
            let missing = match v {
                Verdict::Conflict(m) => m.join(", "),
                _ => unreachable!(),
            };
            let pname = p.clone().unwrap_or_else(|| "—".into());
            md.push_str(&format!(
                "| `{name}` | `{pname}` | {} | {} |\n",
                md_cell(&missing),
                md_cell(&w.join("；"))
            ));
        }
        md.push('\n');
    }

    // -- 2. mapping table -------------------------------------------------
    md.push_str("## 2. 映射表（推断形状 → 投影 struct 名）\n\n");
    md.push_str(
        "> 发射侧可直接复用投影名（字段由 `gen/types.rs` 补足）。仅列对齐行；`S_u_*` 见 §4。\n\n",
    );
    if align_rows.is_empty() {
        md.push_str("（无）\n\n");
    } else {
        md.push_str("| 推断形状 | 投影 struct | 证人 |\n|---|---|---|\n");
        align_rows.sort();
        for (name, p, w) in &align_rows {
            md.push_str(&format!(
                "| `{name}` | `{p}` | {} |\n",
                md_cell(&w.join("；"))
            ));
        }
        md.push('\n');
    }

    // -- 3. new shapes -----------------------------------------------------
    md.push_str("## 3. 新建清单（无投影对应）\n\n");
    let fresh: Vec<&String> = rep
        .shapes
        .iter()
        .filter(|(_, (v, _, _))| matches!(v, Verdict::New))
        .map(|(n, _)| n)
        .collect();
    md.push_str(&format!(
        "共 {} 个：发射侧按推断字段集新建 struct（名字可沿用注册表名）。\n\n",
        fresh.len()
    ));
    for n in fresh.iter().take(400) {
        let fields = res
            .structs
            .get(*n)
            .map(|s| s.iter().cloned().collect::<Vec<_>>().join(", "))
            .unwrap_or_default();
        md.push_str(&format!("- `{n}`（{fields}）\n"));
    }
    if fresh.len() > 400 {
        md.push_str(&format!("- …（其余 {} 个略）\n", fresh.len() - 400));
    }
    md.push('\n');

    // -- 4. join artifacts ---------------------------------------------------
    md.push_str("## 4. join 工件（`S_u_*` 字段并集）\n\n");
    md.push_str(&format!(
        "共 {} 个：{} 个并集被唯一投影覆盖（可直接映射），{} 个随成员判定展开。成员形状的判定在 §2/§3。\n\n",
        n_join_mapped + n_join_open,
        n_join_mapped,
        n_join_open
    ));
    let mut mapped_list = join_rows
        .iter()
        .filter(|(_, p)| p.is_some())
        .collect::<Vec<_>>();
    mapped_list.sort();
    for (n, p) in mapped_list {
        if let Some(pn) = p {
            md.push_str(&format!("- `{n}` → `{pn}`\n"));
        }
    }

    // -- 5. provenance note --------------------------------------------------
    md.push_str("\n## 5. 证据口径\n\n");
    md.push_str("配对只接受两类证人：本文件投影 root 的 **exact** 路径解析（排除同名字段的全局兜底）；局部槽**已定型**为投影名（`await load` 的投影 root）。无证人一律按 §3 新建，不做字段集巧合匹配。\n");
    md.push_str(&format!(
        "\n> 槽图规模：{} 槽 / {} 形状；本报告是旁路产物，不参与生成代码。\n",
        solved.len(),
        res.structs.len()
    ));
    md
}
