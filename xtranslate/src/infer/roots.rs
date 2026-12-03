//! M2 root-cause report: fold every undetermined slot and every defect onto
//! the function or source that CAUSED it, then report one row per cause.
//!
//! PLAN §449 requires exactly this: an upstream fix of `acceptFailHandler`
//! must be reported once, not as 297 member rows. Bypass-only: reads the
//! solved slot graph, writes markdown.

use std::collections::{BTreeMap, BTreeSet};

use super::engine::{ArgTy, InferResult};
use super::typing::{SlotRole, Ty};

/// One aggregated cause: `(kind, root function)`.
#[derive(Default)]
struct Group {
    count: usize,
    owners: BTreeSet<String>,
    /// `(name, file, line)` — first three sightings.
    sample: Vec<(String, String, u32)>,
    /// Deepest hop count seen (0 = the unknown was produced right here).
    hops: usize,
}

impl Group {
    fn note(&mut self, owner: &str, name: &str, file: &str, line: u32, hops: usize) {
        self.count += 1;
        self.owners.insert(owner.to_string());
        if self.sample.len() < 3 {
            self.sample.push((name.to_string(), file.to_string(), line));
        }
        self.hops = self.hops.max(hops);
    }
}

/// Context shared by the attribution walk.
struct Ctx<'a> {
    res: &'a InferResult,
    solved: &'a [Ty],
    reasons: &'a BTreeMap<String, String>,
    /// `(owner, local name) -> slot` for member-root lookups.
    locals: BTreeMap<(String, String), usize>,
}

impl<'a> Ctx<'a> {
    fn new(res: &'a InferResult, solved: &'a [Ty], reasons: &'a BTreeMap<String, String>) -> Self {
        let mut locals = BTreeMap::new();
        for (i, slot) in res.slots.iter().enumerate() {
            if matches!(slot.role, SlotRole::Local) {
                locals.insert((slot.owner.clone(), slot.name.clone()), i);
            }
        }
        Self {
            res,
            solved,
            reasons,
            locals,
        }
    }

    /// The local a member path hangs off (`resp.a.b` → `resp`). `ret` roots are
    /// synthesised by the shape scan and have no local at all.
    fn root_local(&self, slot: usize, name: &str) -> Option<usize> {
        let root = name
            .split('.')
            .next()
            .unwrap_or(name)
            .split('[')
            .next()
            .unwrap_or(name);
        if root == "ret" {
            return None;
        }
        self.locals
            .get(&(self.res.slots[slot].owner.clone(), root.to_string()))
            .copied()
    }

    /// A corpus function by its JS callee name. Unique names are
    /// `<module>_<path>` in snake_case, so the callee is snake-normalised and
    /// matched as a suffix (`getMsg` → `js_user_trans_get_msg`).
    fn corpus_fn(&self, callee: &str) -> Option<Result<&String, usize>> {
        if let Some((k, _)) = self.res.fn_index.get_key_value(callee) {
            return Some(Ok(k));
        }
        let snake = to_snake(callee);
        let suffix = format!("_{snake}");
        let hits: Vec<&String> = self
            .res
            .fn_index
            .keys()
            .filter(|k| k.as_str() == snake || k.ends_with(&suffix))
            .collect();
        match hits.len() {
            0 => None,
            1 => Some(Ok(hits[0])),
            n => Some(Err(n)),
        }
    }
}

/// `getAgeFromIDCard` → `get_age_from_id_card`, `Object.assign` →
/// `object_assign`: the symbol table's unique-name spelling.
fn to_snake(s: &str) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if ch == '.' || ch == '-' || ch == ' ' {
            out.push('_');
        } else if ch.is_ascii_uppercase() {
            let prev_lower = i > 0
                && s.chars()
                    .nth(i - 1)
                    .map(|p| p.is_ascii_lowercase() || p.is_ascii_digit())
                    .unwrap_or(false);
            if prev_lower {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

/// The platform families the corpus calls. The first two can be typed by the
/// schema projection; the rest need an upstream contract.
fn host_family(callee: &str) -> Option<&'static str> {
    match callee {
        "graphql" | "graphqlThrow" | "gql" | "gql_complete" => Some("host:graphql"),
        "load" => Some("host:load"),
        "golang" | "golangThrow" | "golangComplete" => Some("host:golang"),
        "funcScript" => Some("host:funcscript"),
        "JSON.parse" => Some("dynamic:json"),
        _ if callee.starts_with("eop") => Some("host:eop"),
        _ if callee.starts_with("redis") || callee.starts_with("save") => Some("host:store"),
        _ => None,
    }
}

/// Attribute an origin string (`await:golang`, `call:JSON.parse`) to the
/// family / corpus fn that PRODUCED the value. `None` when the source is not
/// a producer form (`ident`, `literal:*`, `expr`, empty…).
fn producer_kind(ctx: &Ctx<'_>, src: &str) -> Option<(String, Option<String>)> {
    if src.starts_with("literal:") {
        // `literal:object` would otherwise read as a call to a fn `object`.
        return None;
    }
    let (_, callee) = src.split_once(':')?;
    if let Some(fam) = host_family(callee) {
        return Some((fam.to_string(), None));
    }
    if callee.starts_with("JSON.") {
        return Some(("dynamic:json".to_string(), None));
    }
    match ctx.corpus_fn(callee) {
        Some(Ok(f)) => {
            let unknown_ret = ctx
                .res
                .fn_index
                .get(f)
                .map(|info| matches!(ctx.solved[info.ret], Ty::Unknown))
                .unwrap_or(false);
            if unknown_ret {
                return Some(("corpus_fn".to_string(), Some(f.clone())));
            }
            return Some(("corpus_fn_typed".to_string(), Some(f.clone())));
        }
        Some(Err(n)) => {
            return Some((
                "corpus_fn_ambiguous".to_string(),
                Some(format!("{callee}（{n} 个同名）")),
            ));
        }
        None => {}
    }
    // Receiver-derived values: an array/string method on an untyped
    // receiver says nothing, so the RECEIVER is the root cause.
    if is_member_method(callee) {
        return Some((format!("derived:{callee}"), None));
    }
    Some((format!("host:lib:{callee}"), None))
}

/// Why is this slot ⊥? Returns `(kind, root function, hops)`.
fn cause_of(
    ctx: &Ctx<'_>,
    i: usize,
    depth: usize,
    seen: &mut BTreeSet<usize>,
) -> (String, Option<String>, usize) {
    let slot = &ctx.res.slots[i];

    // A param is fed by call sites, not by a `source`.
    if let SlotRole::Param(_) = slot.role {
        // The entry's `req` is injected by the host and typed by the schema
        // contract — the same bucket the ticket calls `host_injected`.
        let entry_req = slot.name == "req"
            && ctx
                .res
                .fn_index
                .get(&slot.owner)
                .map(|i| i.is_entry)
                .unwrap_or(false);
        if entry_req {
            return ("host_contract".to_string(), None, depth);
        }
        let mut best: Option<(String, Option<String>, usize)> = None;
        for (param, cand, _site) in &ctx.res.param_args {
            if *param != i {
                continue;
            }
            let got = match cand {
                ArgTy::Slot(a) => {
                    if !seen.insert(*a) {
                        continue;
                    }
                    cause_of(ctx, *a, depth + 1, seen)
                }
                // A ⊥ argument says nothing: the root cause is on the argument
                // side, which this walk reports as "unknown argument".
                ArgTy::Known(t) => {
                    let kind = if matches!(t, Ty::Unknown) {
                        "arg_unknown".to_string()
                    } else {
                        format!("arg_typed:{}", t)
                    };
                    (kind, None, depth)
                }
                ArgTy::Approx(t) => (format!("arg_approx:{}", t), None, depth),
            };
            if best.as_ref().is_none_or(|b| got.2 > b.2) {
                best = Some(got);
            }
        }
        // P0: an entry function's parameters are injected by the dispatch
        // layer (`route`/`main` handlers receive them from the platform), so
        // a no-call-site entry param is a host contract, not a corpus gap.
        // Same bucket as `req` above and the ticket's `host_injected`.
        if best.is_none()
            && ctx
                .res
                .fn_index
                .get(&slot.owner)
                .map(|i| i.is_entry)
                .unwrap_or(false)
        {
            return ("host_contract".to_string(), None, depth);
        }
        return best.unwrap_or_else(|| ("param_no_callsite".to_string(), None, depth));
    }

    // A member path takes its producer from the root local. Same value, same
    // hop: the root is not one step further upstream.
    if matches!(slot.role, SlotRole::Field) {
        if let Some(root) = ctx.root_local(i, &slot.name) {
            if !seen.insert(root) {
                return ("cycle".to_string(), None, depth);
            }
            return cause_of(ctx, root, depth, seen);
        }
        // `ret.<field>` — the returned object itself. A boundary fn's ret
        // carries its producer in the ret source (P0): re-attribute instead
        // of the generic "dynamic return".
        let owner = slot.owner.clone();
        if ctx.reasons.contains_key(&owner) {
            if let Some(info) = ctx.res.fn_index.get(&owner) {
                let ret = info.ret;
                if seen.insert(ret) {
                    if let Some((k, f)) = producer_kind(ctx, ctx.res.slots[ret].source.as_str()) {
                        return (k, f, depth);
                    }
                }
            }
            return ("ret_dynamic".to_string(), Some(owner), depth);
        }
        return ("ret_field".to_string(), Some(owner), depth);
    }

    // A Ret slot of a boundary fn: the recorded source names the producer
    // (`await:golang`, `call:JSON.parse`, a corpus fn…) — that is the real
    // cause, not "this function returns something dynamic".
    if matches!(slot.role, SlotRole::Ret) {
        let owner = slot.owner.clone();
        if ctx.reasons.contains_key(&owner) {
            if let Some((k, f)) = producer_kind(ctx, slot.source.as_str()) {
                return (k, f, depth);
            }
            return ("ret_dynamic".to_string(), Some(owner), depth);
        }
        return ("ret_no_evidence".to_string(), Some(owner), depth);
    }

    let src = slot.source.as_str();
    if src.is_empty() {
        return ("no_source".to_string(), None, depth);
    }

    // Literals and constructors have no callee: check them before splitting on
    // `:` or `literal:object` would read as a call to a function `object`.
    match src {
        "literal:object" | "literal:array" | "literal:scalar" => {
            return ("constructed".to_string(), None, depth);
        }
        "expr" | "ident" | "cond" | "logical" => return ("expr".to_string(), None, depth),
        // A loop binding takes its value from the iterated container, so the
        // container is the thing to type.
        "for-of" | "for-in" => return (format!("iter:{src}"), None, depth),
        _ => {}
    }
    if let Some(ctor) = src.strip_prefix("new:") {
        return (format!("constructed:{ctor}"), None, depth);
    }

    // Any remaining `x:y` source is a producer form; `producer_kind` never
    // returns None here (the non-producer forms were matched above).
    if let Some((k, f)) = producer_kind(ctx, src) {
        return (k, f, depth);
    }

    (format!("src:{src}"), None, depth)
}

/// `a.filter` / `cols.find` — a method call on some receiver. The display name
/// of a method call is sometimes the bare method (`filter`, `find`), so the
/// well-known container methods count too.
fn is_member_method(callee: &str) -> bool {
    if callee.contains('.') {
        return true;
    }
    matches!(
        callee,
        "map"
            | "filter"
            | "find"
            | "findIndex"
            | "some"
            | "every"
            | "reduce"
            | "forEach"
            | "sort"
            | "slice"
            | "splice"
            | "concat"
            | "join"
            | "split"
            | "trim"
            | "replace"
            | "substring"
            | "substr"
            | "indexOf"
            | "includes"
            | "push"
            | "pop"
            | "shift"
            | "unshift"
            | "keys"
            | "values"
            | "entries"
    )
}

fn kind_family(kind: &str) -> &'static str {
    if kind == "host_contract" || kind.starts_with("host:") || kind.starts_with("dynamic:") {
        "平台 / 宿主（网关、动态 JSON、宿主契约）"
    } else if kind == "corpus_fn" {
        "语料函数（ret 未定型，链式传染）"
    } else if kind.starts_with("corpus_fn_") {
        "语料函数（其它形态）"
    } else if kind.starts_with("ret_") {
        "返回值 / 返回对象"
    } else if kind.starts_with("constructed") {
        "构造型对象 / 数组"
    } else if kind.starts_with("derived:") {
        "接收者派生（数组/字符串方法）"
    } else if kind.starts_with("iter:") {
        "迭代绑定（元素类型来自容器）"
    } else if kind == "expr" || kind == "no_source" {
        "表达式或无来源"
    } else if kind.starts_with("param_") || kind.starts_with("arg_") {
        "参数透传（无调用点或无信息实参）"
    } else {
        "其它"
    }
}

fn kind_note(kind: &str) -> String {
    match kind {
        "host_contract" => {
            "入口参数（`req`/`code`/`remark` 等）由平台注入；按前端契约/schema 定型，无需补 JSDoc"
                .into()
        }
        "host:graphql" => "查询文本 × schema 投影可定型；未覆盖的字段需上游补 schema 或契约".into(),
        "host:load" => "订单字段走 schema 投影；`myself.*` 之外由前端契约收敛".into(),
        "host:golang" => {
            "ES 聚合响应，无 schema 可依；需上游给出响应形状（或 json_schema 契约）".into()
        }
        "host:eop" => "EOP 接口响应，无 schema；需契约文档".into(),
        "host:funcscript" => "funcScript 返回 `{errmsg, msg}` 一类；需契约".into(),
        "host:store" => "缓存/落库返回值（redis*/save*）；需契约".into(),
        "dynamic:json" => "动态 JSON；按 D1 动态键归 Map，需契约".into(),
        "corpus_fn" => "该函数 ret 未定型；修它连带解决下列使用方".into(),
        "corpus_fn_typed" => "被调函数 ret 已定型（多为动态键读取），需复核".into(),
        "ret_dynamic" => "返回动态值（JSON.parse / 客串表达式）；需上游收窄".into(),
        "ret_no_evidence" => "返回位没有任何可用证据；补 `@returns {T}`".into(),
        "ret_field" => "返回对象字段未被赋值证据覆盖；补 `@returns` 内联对象或 `@type`".into(),
        "constructed" => "构造型根；可用 typedef 匹配（草稿 §2）或补 `@type {Name}`".into(),
        "expr" => "纯表达式/条件值，无外部来源；补 `@param`/`@type`".into(),
        "no_source" => "局部无赋值来源（for-of / 解构左值），推断侧待补".into(),
        "param_no_callsite" => "无调用点（宿主回调或导出入口）；补 `@param`".into(),
        "arg_unknown" => "实参同为 ⊥；根因在实参一侧，按上表继续追".into(),
        "corpus_fn_ambiguous" => "同名函数分属多个模块；按调用方 import 确认归属".into(),
        other if other.starts_with("constructed:") => format!(
            "构造 `{}`；字段随构造参数，补 `@returns` 内联对象",
            other.trim_start_matches("constructed:")
        ),
        other if other.starts_with("derived:") => format!(
            "`{}` 的接收者未定型：先修接收者",
            other.trim_start_matches("derived:")
        ),
        other if other.starts_with("iter:") => format!(
            "`{}` 绑定未定型：补被迭代容器（数组/Map）的类型或上游 `@param`",
            other.trim_start_matches("iter:")
        ),
        other if other.starts_with("host:lib:") => format!(
            "库函数 `{}` 的返回类型未定；补该函数的 `@returns`",
            other.trim_start_matches("host:lib:")
        ),
        other if other.starts_with("arg_typed:") => {
            "实参已定型但参数未定型（传播缺口，需复核）".into()
        }
        _ => "见工单".into(),
    }
}

fn esc(s: &str) -> String {
    s.replace('|', "\\|")
}

/// `baseline` is the one-line metric header used by every generated doc.
pub fn render(
    res: &InferResult,
    solved: &[Ty],
    roots: &[usize],
    problems: &[super::typing::Problem],
    reasons: &BTreeMap<String, String>,
    baseline: &str,
) -> String {
    let ctx = Ctx::new(res, solved, reasons);

    // ---- attribute every undetermined eq-class ---------------------------
    let mut groups: BTreeMap<(String, Option<String>), Group> = BTreeMap::new();
    let mut seen_undet: BTreeSet<usize> = BTreeSet::new();
    let mut total = 0usize;
    for (i, slot) in res.slots.iter().enumerate() {
        if !matches!(solved[i], Ty::Unknown) {
            continue;
        }
        if matches!(slot.role, SlotRole::Local) {
            continue;
        }
        if !seen_undet.insert(roots[i]) {
            continue;
        }
        let mut seen = BTreeSet::new();
        seen.insert(i);
        let (kind, root_fn, hops) = cause_of(&ctx, i, 0, &mut seen);
        groups.entry((kind, root_fn)).or_default().note(
            &slot.owner,
            &slot.name,
            &slot.file,
            slot.line,
            hops,
        );
        total += 1;
    }

    // ---- family roll-up --------------------------------------------------
    let mut fam: BTreeMap<&'static str, (usize, BTreeSet<String>)> = BTreeMap::new();
    for ((kind, _), g) in &groups {
        let e = fam.entry(kind_family(kind)).or_default();
        e.0 += g.count;
        e.1.insert(kind.clone());
    }
    let fn_roots = groups.keys().filter(|(k, _)| k == "corpus_fn").count();

    let mut md = String::new();
    md.push_str("# sv-typing M2 报告：未定与缺陷的根因归并\n\n");
    md.push_str("> 由 `sv-typing --stage b --roots-out` 自动生成，数据源为该次推断的槽图。\n");
    md.push_str(&format!("> 生成基线：{baseline}\n"));
    md.push_str(
        "> 口径：每条未定槽（按等式类去重）与每条缺陷归到**产生未知的那个函数/来源**，同根因的成员合并成一行，不逐成员展开（PLAN §449）。\n\n",
    );

    md.push_str("## 1. 归并总览\n\n");
    md.push_str(&format!(
        "未定 **{total}** 条 → **{}** 个根因，其中**函数级根因 {fn_roots} 个**（语料函数自身的 ret 未定型）。\n\n",
        groups.len()
    ));
    md.push_str("| 族 | 条数 | 根因种类数 |\n|---|---|---|\n");
    let mut fam_rows: Vec<(&str, usize, usize)> =
        fam.iter().map(|(k, (n, s))| (*k, *n, s.len())).collect();
    fam_rows.sort_by_key(|r| std::cmp::Reverse(r.1));
    for (k, n, c) in &fam_rows {
        md.push_str(&format!("| {k} | {n} | {c} |\n"));
    }
    md.push('\n');

    // ---- grouped sections -------------------------------------------------
    // Each section is a reading aid, not the raw data: the full per-slot list
    // lives in `sv_typing.json` and the repair ticket.
    const LIMIT: usize = 25;
    let section = |md: &mut String,
                   title: &str,
                   note: Option<&str>,
                   pred: &dyn Fn(&str) -> bool| {
        let mut rows: Vec<(&(String, Option<String>), &Group)> =
            groups.iter().filter(|((k, _), _)| pred(k)).collect();
        if rows.is_empty() {
            return;
        }
        rows.sort_by_key(|(_, g)| std::cmp::Reverse(g.count));
        let shown = rows.len().min(LIMIT);
        let hidden: usize = rows.iter().skip(LIMIT).map(|(_, g)| g.count).sum();
        md.push_str(&format!("\n## {title}\n\n"));
        if let Some(n) = note {
            md.push_str(&format!("> {n}\n\n"));
        }
        md.push_str("| 根因 | 条数 | 使用方函数 | 代表位置 | 处置 |\n|---|---|---|---|---|\n");
        for ((kind, root), g) in rows.iter().take(shown) {
            let label = match root {
                Some(f) => format!("`{kind}` `{f}`"),
                None => format!("`{kind}`"),
            };
            let sample = g
                .sample
                .first()
                .map(|(name, file, line)| format!("{}:{} `{}`", file, line, name))
                .unwrap_or_default();
            let hops = if g.hops > 0 {
                format!("（链深 {}）", g.hops)
            } else {
                String::new()
            };
            md.push_str(&format!(
                "| {} | {} | {}{} | {} | {} |\n",
                label,
                g.count,
                g.owners.len(),
                hops,
                esc(&sample),
                kind_note(kind)
            ));
        }
        if rows.len() > shown {
            md.push_str(&format!(
                "\n> 其余 **{}** 组（合计 **{}** 条）按条数降序略去；逐槽明细见 `sv_typing.json` 与工单。\n",
                rows.len() - shown,
                hidden
            ));
        }
    };

    section(
        &mut md,
        "2. 平台与宿主原因",
        Some("网关与动态来源不属于上游代码缺陷：schema 投影（M2）与前端契约负责收敛。"),
        &|k| k == "host_contract" || k.starts_with("host:") || k.starts_with("dynamic:"),
    );
    section(
        &mut md,
        "3. 语料函数根因",
        Some("这些函数的 `ret` 仍未定型，凡是消费它的位置都会一起 ⊥；修一个函数连带解决一族。"),
        &|k| k.starts_with("corpus_fn"),
    );
    section(&mut md, "4. 返回值与返回对象", None, &|k| {
        k.starts_with("ret_")
    });
    section(&mut md, "5. 构造型与表达式", None, &|k| {
        k.starts_with("constructed")
            || k == "expr"
            || k == "no_source"
            || k.starts_with("src:")
            || k.starts_with("derived:")
            || k.starts_with("iter:")
    });
    section(&mut md, "6. 参数透传", None, &|k| {
        k.starts_with("param_") || k.starts_with("arg_")
    });

    // ---- defects by root function ---------------------------------------
    let mut defs: BTreeMap<&str, Vec<&super::typing::Problem>> = BTreeMap::new();
    for p in problems {
        if matches!(p.kind, super::typing::ProblemKind::Conflict) {
            defs.entry(p.label.as_str()).or_default().push(p);
        }
    }
    md.push_str("\n## 7. 缺陷按根因函数归并\n\n");
    md.push_str(
        "> 值冲突 = 同一物理槽上的两种证据；JSDoc 不符与代码哨兵见工单「代码整改」/「待确认与补声明」。\n\
         > `::local` 行只落在局部变量上（D8：局部变量不需要相位一类型），属推断统计，不列上游整改。\n\n",
    );
    md.push_str("| 根因槽 | 类型冲突 |\n|---|---|\n");
    let mut defs_sorted: Vec<(&str, Vec<&super::typing::Problem>)> = defs.into_iter().collect();
    defs_sorted.sort_by_key(|(k, _)| k.to_string());
    let (local_defs, up_defs): (Vec<_>, Vec<_>) = defs_sorted
        .into_iter()
        .partition(|(label, _)| label.ends_with("::local"));
    for (label, ps) in up_defs.iter().chain(local_defs.iter()) {
        let detail = ps
            .iter()
            .map(|p| p.detail.clone())
            .collect::<Vec<_>>()
            .join("; ");
        let tag = if label.ends_with("::local") {
            "（D8，不入整改）"
        } else {
            ""
        };
        md.push_str(&format!("| `{}`{} | {} |\n", esc(label), tag, esc(&detail)));
    }

    md.push_str(
        "\n## 8. 与工单、草稿的关系\n\n\
- 工单 `CORPUS_REPAIR_TICKET.md`：逐条整改（8 条）与逐项未定明细；本报告是它的上一层视角。\n\
- 草稿 `JSDOC_SUGGESTIONS.md`：可直接粘贴的声明；本报告 §2–§6 说明每条建议为什么需要。\n\
- §2 的平台原因归 schema 投影（M2）与前端契约，不是上游代码缺陷。\n\n\
> AI生成\n",
    );
    md
}
