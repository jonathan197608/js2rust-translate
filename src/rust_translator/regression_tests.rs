//! 回归测试：批 7/8/9 语义修复的钉子（census 治理支线的行为不变量）。
//!
//! 每组测试翻译一段最小 JS 并断言生成码的**具体形态**——这些修复都动在发射
//! 层，形态断言比"能翻译"更贴近缺陷本身：
//! - 批 8 C1/C3：try 内可抛操作（`new RegExp` / `JSON.parse`）必须发真可抛
//!   形态（编译检查 match + Err 进 catch label），错误路径不得被塌缩吞掉；
//!   try 外保持原塌缩（无错误路径可进 catch，语义等价）；
//! - 批 7 N48a：裸声明 + 双锚点（if/else 合并 / 赋值下移）不再留 `let x;`；
//! - 批 9 N48-2c：嵌套 fn 对捕获变量的 member 写必须跨层回传
//!   （`[ret, wb_params.., wb_captures..]` 契约 + 调用点装载）；
//! - 批 9 死槽抑制：调用后不可观测的装载必须丢弃，可观测的必须保留
//!   （模型内死槽、try-finally 返回位 + finalizer 引用检查）；
//! - N48-1：`===` 的复杂表达式操作数不得被字符串化成源码文本。

use crate::rust_translator::TranslateOutcome;

fn translate(rel_path: &str, src: &str) -> String {
    match crate::rust_translator::translate_func_fn(
        rel_path, src, None, None, "main", None, None, None, false,
    ) {
        TranslateOutcome::Translated(code) => code,
        TranslateOutcome::Failed(e) => panic!("translate failed: {e}"),
    }
}

// ---------------------------------------------------------------- 批 8 C1

const RE_IN_TRY: &str = r#"
async function main(s) {
    try {
        const re = new RegExp(s);
        return {"ok": re.test("abc")};
    } catch (e) {
        return {"errMsg": String(e.message)};
    }
}
"#;

#[test]
fn c1_regex_in_try_emits_compile_check_break() {
    let out = translate("func/re_try.js", RE_IN_TRY);
    // 编译检查形态：非法 pattern 由 Err 分支 break 进 catch label
    assert!(
        out.contains("match regex::Regex::new(&__re_p)"),
        "try 内 new RegExp 应发编译检查 match:\n{out}"
    );
    assert!(
        out.contains("Err(__e) => break '__try_0 Err("),
        "Err 分支应 break 进 try label（错误路径真实可达）:\n{out}"
    );
    // catch 侧可读 e.message（fallible 载荷约定 {"message": ..}）
    assert!(
        out.contains("(\"message\""),
        "Err 载荷应为 message 约定:\n{out}"
    );
    assert!(
        out.contains("K(\"message\")"),
        "catch 内 e.message 应可读:\n{out}"
    );
}

const RE_OUTSIDE_TRY: &str = r#"
async function main(s) {
    const re = new RegExp(s);
    return {"ok": re.test("abc")};
}
"#;

#[test]
fn c1_regex_outside_try_stays_collapsed() {
    let out = translate("func/re_out.js", RE_OUTSIDE_TRY);
    // try 外没有 catch 可进：保持原塌缩形态（与修复前一致）
    assert!(
        out.contains("let re: String = s.as_str().unwrap_or(\"\").to_string();"),
        "try 外 new RegExp 应保持塌缩形态:\n{out}"
    );
    assert!(
        !out.contains("regex::Regex::new"),
        "try 外不应发编译检查形态:\n{out}"
    );
}

// ---------------------------------------------------------------- 批 8 C3

const PARSE_IN_TRY: &str = r#"
async function main(s) {
    try {
        const v = JSON.parse(s);
        return v;
    } catch (e) {
        return {"errMsg": String(e)};
    }
}
"#;

#[test]
fn c3_json_parse_in_try_emits_checked_match() {
    let out = translate("func/parse_try.js", PARSE_IN_TRY);
    assert!(
        out.contains("match serde_json::from_str::<serde_json::Value>("),
        "try 内 JSON.parse 应发 checked match:\n{out}"
    );
    assert!(
        out.contains("Err(__e) => break '__try_0 Err("),
        "解析错误应 break 进 try label:\n{out}"
    );
    assert!(
        out.contains("(\"message\""),
        "Err 载荷应为 message 约定:\n{out}"
    );
}

const PARSE_OUTSIDE_TRY: &str = r#"
async function main(s) {
    const v = JSON.parse(s);
    return v;
}
"#;

#[test]
fn c3_json_parse_outside_try_stays_collapsed() {
    let out = translate("func/parse_out.js", PARSE_OUTSIDE_TRY);
    assert!(
        out.contains(".unwrap_or(serde_json::Value::Null);"),
        "try 外 JSON.parse 应保持 unwrap_or(Null) 塌缩:\n{out}"
    );
    assert!(
        !out.contains("match serde_json::from_str"),
        "try 外不应发 checked match:\n{out}"
    );
}

// ---------------------------------------------------------------- 批 7 N48a

const LATE_INIT_IF_ELSE: &str = r#"
async function main(c) {
    let x;
    if (c) { x = 1; } else { x = 2; }
    return x;
}
"#;

#[test]
fn n48a_if_else_anchor_merges_declaration() {
    let out = translate("func/late_init.js", LATE_INIT_IF_ELSE);
    assert!(
        out.contains("let x: i64 = if json_to_js_bool(&c)"),
        "if/else 双锚点应合并为带初始化声明:\n{out}"
    );
    assert!(!out.contains("let x: i64;"), "合并后不得残留裸声明:\n{out}");
}

const LATE_INIT_MOVE_DOWN: &str = r#"
async function main(c) {
    let y;
    y = 3;
    return y;
}
"#;

#[test]
fn n48a_move_down_anchor_merges_assignment() {
    let out = translate("func/late_init_move.js", LATE_INIT_MOVE_DOWN);
    assert!(
        out.contains("let y: i64 = 3;"),
        "赋值下移应合并声明与初始化:\n{out}"
    );
    assert!(!out.contains("let y: i64;"), "合并后不得残留裸声明:\n{out}");
}

// N48a-2 × MoveDown：带可分离字面量初值的声明（fold_init_decls）也必须
// 走同一条下移路径——初值是死值，直接并入首次赋值即消除 needless_late_init。
const LATE_INIT_MOVE_DOWN_INIT: &str = r#"
async function main(u) {
    let booking = "";
    booking = "seat-a";
    return booking;
}
"#;

#[test]
fn n48a2_move_down_merges_initialized_declaration() {
    let out = translate("func/late_init_move_init.js", LATE_INIT_MOVE_DOWN_INIT);
    assert!(
        out.contains("let booking: String = "),
        "带初值声明的下移应并入首次赋值:\n{out}"
    );
    assert!(
        !out.contains("let booking: String;"),
        "合并后不得残留裸声明（needless_late_init）:\n{out}"
    );
}

// 同一路径的 mut 半：初始化之后还有再写 → 合并后的绑定必须带 mut。
const LATE_INIT_MOVE_DOWN_MUT: &str = r#"
async function main(c) {
    let total = 0;
    total = 1;
    if (c) { total = 2; }
    return total;
}
"#;

#[test]
fn n48a2_move_down_carries_mut_verdict() {
    let out = translate("func/late_init_move_mut.js", LATE_INIT_MOVE_DOWN_MUT);
    assert!(
        out.contains("let mut total: i64 = 1;"),
        "再写后的下移应保留 mut:\n{out}"
    );
    assert!(
        !out.contains("let total: i64;"),
        "合并后不得残留裸声明:\n{out}"
    );
}

// ---------------------------------------------------------------- 批 9 N48-2c

const CAPTURE_DIRECT: &str = r#"
async function main(orderData) {
    async function query() {
        orderData["name"] = "x";
    }
    await query();
    return orderData;
}
"#;

#[test]
fn n48_2c_capture_member_write_rides_back() {
    let out = translate("func/capture_direct.js", CAPTURE_DIRECT);
    // 被调侧：契约尾部携带捕获写回槽
    assert!(
        out.contains(
            "Ok(serde_json::Value::Array(vec![serde_json::Value::Null, order_data.clone()]))"
        ),
        "嵌套 fn 应返回 [ret, order_data] 写回数组:\n{out}"
    );
    // 调用侧：捕获作为尾随实参 + 装载写回
    assert!(
        out.contains("vec![order_data.clone()]"),
        "调用点应把捕获按值传入:\n{out}"
    );
    assert!(
        out.contains("order_data = __wb[1].clone();"),
        "调用点应装载捕获写回:\n{out}"
    );
}

const CAPTURE_ALIAS: &str = r#"
async function main(orderData) {
    async function query(objectName) {
        const staffObj = orderData[objectName];
        staffObj["name"] = "x";
    }
    await query("a");
    return orderData;
}
"#;

#[test]
fn n48_2c_alias_capture_write_rides_back() {
    let out = translate("func/capture_wb.js", CAPTURE_ALIAS);
    // 别名对写回（Batch3.5）：staffObj 的 member 写落到 orderData[key]
    assert!(
        out.contains("order_data[&object_name] = staff_obj.clone();"),
        "别名写应回落到源槽:\n{out}"
    );
    assert!(
        out.contains(
            "Ok(serde_json::Value::Array(vec![serde_json::Value::Null, order_data.clone()]))"
        ),
        "别名写穿的捕获也应进写回数组:\n{out}"
    );
    assert!(
        out.contains("order_data = __wb[1].clone();"),
        "调用点应装载别名写回:\n{out}"
    );
}

const DEAD_SLOT: &str = r#"
async function main(orderData) {
    async function query() {
        orderData["name"] = "x";
    }
    await query();
    return 1;
}
"#;

#[test]
fn n48_2c_dead_slot_load_dropped() {
    let out = translate("func/dead_slot.js", DEAD_SLOT);
    // 调用后不可观测（变量再也不读）→ 装载必须丢弃（否则 unused_assignments）
    assert!(
        out.contains("__wb[0].clone()"),
        "调用本身仍应取返回值:\n{out}"
    );
    assert!(
        !out.contains("order_data = __wb[1]"),
        "不可观测的写回装载应被丢弃:\n{out}"
    );
    // 被调侧契约不变（后端仍返回写回槽，只是调用方不消费）
    assert!(
        out.contains(
            "Ok(serde_json::Value::Array(vec![serde_json::Value::Null, order_data.clone()]))"
        ),
        "被调侧写回数组应保持不变:\n{out}"
    );
}

// ------------------------------------------- 批 9 try-finally 返回位死槽

const TRYFIN_BLIND: &str = r#"
async function main(ctx) {
    async function q() {
        ctx["a"] = 1;
    }
    try {
        return await q();
    } finally {
        const z = 1;
    }
}
"#;

#[test]
fn tryfin_return_load_dropped_when_finalizer_blind() {
    let out = translate("func/tryfin_strip.js", TRYFIN_BLIND);
    assert!(
        out.contains("__wb[0].clone()"),
        "返回位调用仍应取返回值:\n{out}"
    );
    assert!(
        !out.contains("ctx = __wb[1]"),
        "finalizer 不读 ctx → 返回位写回装载应剥除:\n{out}"
    );
}

const TRYFIN_AWARE: &str = r#"
async function main(ctx) {
    async function q() {
        ctx["a"] = 1;
    }
    try {
        return await q();
    } finally {
        ctx["b"] = 2;
    }
}
"#;

#[test]
fn tryfin_return_load_kept_when_finalizer_reads() {
    let out = translate("func/tryfin_keep.js", TRYFIN_AWARE);
    assert!(
        out.contains("ctx = __wb[1].clone();"),
        "finalizer 读 ctx → 返回位写回装载必须保留:\n{out}"
    );
}

// ---------------------------------------------------------------- N48-1

const STRCMP: &str = r#"
async function main(booking) {
    const list = booking.list || [];
    const found = list.find((b) => String(b?.date) === booking.date);
    return found;
}
"#;

#[test]
fn n48_1_comparison_operand_not_stringified() {
    let out = translate("func/strcmp.js", STRCMP);
    // 旧缺陷：RHS 是复杂表达式时被重新加引号成**源码文本**（恒 false）
    assert!(
        !out.contains("\"u(g("),
        "比较右操作数不得被字符串化成 Rust 表达式文本:\n{out}"
    );
    assert!(
        !out.contains("\"String("),
        "比较右操作数不得被字符串化成 JS 源码文本:\n{out}"
    );
    // 谓词应为表达式比较（脱敏/日期比较走一侧取值对拍）
    assert!(out.contains("s == "), "谓词应是表达式比较:\n{out}");
}

// ------------------------------------------------- 语料更新引入的内建（Batch 11 钉子）
// Number.isSafeInteger / Number.isNaN 的浮点分支是语义敏感位：
// JS 的 2^53-1 边界、NaN 恒假比较都必须在发射形态里显式表达。

const SAFE_INTEGER_FLOAT: &str = r#"
async function main(s) {
    const visitCount = Number(s);
    return Number.isSafeInteger(visitCount);
}
"#;

#[test]
fn number_is_safe_integer_float_arm_is_exact() {
    let out = translate("func/safe_int.js", SAFE_INTEGER_FLOAT);
    assert!(
        out.contains("is_finite()") && out.contains("fract() == 0.0"),
        "isSafeInteger 浮点分支应含 is_finite + 整数性判定:\n{out}"
    );
    assert!(
        out.contains("9007199254740991.0"),
        "isSafeInteger 必须按 2^53-1 上界判定:\n{out}"
    );
}

const IS_NAN_FLOAT: &str = r#"
async function main(s) {
    const t = Number(s);
    return Number.isNaN(t);
}
"#;

#[test]
fn number_is_nan_float_arm_uses_is_nan() {
    let out = translate("func/nan_float.js", IS_NAN_FLOAT);
    assert!(
        out.contains(".is_nan()"),
        "Number.isNaN 浮点分支应发 is_nan():\n{out}"
    );
}

// Set / Map / Error 的构造是内联块发射（无 jsrt 函数），S2 只能镜像审计；
// 这里钉住真实发射形态，防止审计镜像与实现漂移。
const NEW_SET_MAP_ERROR: &str = r#"
async function main(u) {
    const xs = [...new Set(["b", "a", "b"])];
    const m = new Map();
    m.set("k", "v");
    if (xs.length === 0) {
        throw new Error("empty");
    }
    return m.get("k");
}
"#;

#[test]
fn new_set_map_error_emissions_are_pinned() {
    let out = translate("func/set_map_err.js", NEW_SET_MAP_ERROR);
    assert!(
        out.contains("if !__s.contains(&e) { __s.push(e); }"),
        "new Set 应发构造期字符串去重:\n{out}"
    );
    assert!(
        out.contains("Vec::<(String, String)>::new()"),
        "new Map() 应发 Vec<(String, String)>:\n{out}"
    );
    assert!(
        out.contains("__e.1 = __v;"),
        "map.set 应按字符串键 upsert:\n{out}"
    );
    assert!(
        out.contains("Err(\"empty\".to_string())"),
        "throw new Error(msg) 应收敛为 Err(消息):\n{out}"
    );
}

// P1 钉子：JSON.stringify 的发射形态（S2 审计镜像的源头）。
const STRINGIFY_SHAPE: &str = r#"
async function main(o) {
    return JSON.stringify(o.data);
}
"#;

#[test]
fn json_stringify_emission_shape_is_pinned() {
    let out = translate("func/stringify_shape.js", STRINGIFY_SHAPE);
    assert!(
        out.contains("serde_json::to_string(&"),
        "JSON.stringify 应发 serde_json::to_string(&值):\n{out}"
    );
    assert!(
        out.contains(".unwrap_or_default()"),
        "序列化失败应折叠空串（S2 审计列记录该折叠）:\n{out}"
    );
}

// B1（发射器审计批）：Number 族修复后的发射形态。parseInt/parseFloat 都走
// jsrt::misc 的 ES 19.2.4/19.2.5 助手（前缀解析 + NaN 哨兵），
// 与旧内联形态（parse::<i64>().unwrap_or(0) / parse::<f64>().unwrap_or(NAN)）
// 的差异正是修复本体——形态钉住防止回退。
const PARSE_INT_RADIX: &str = r#"
async function main(count) {
    const label = count + "件";
    const n = parseInt(label, 10);
    const m = parseInt(count);
    return label + ":" + n + ":" + m;
}
"#;

#[test]
fn parse_int_emission_delegates_to_jsrt() {
    let out = translate("func/parse_int_radix.js", PARSE_INT_RADIX);
    assert!(
        out.contains("jsrt::misc::parse_int("),
        "parseInt 应委托 jsrt::misc::parse_int（前缀解析 + NaN 哨兵）:
{out}"
    );
    assert!(
        out.contains(", 10)") && out.contains(", 0)"),
        "字面量 radix 10 与无 radix（0 = 自动 0x）应分别传 10/0:\n{out}"
    );
    assert!(
        out.contains("parse_int(&(label), 10)"),
        "String 绑定应以负载借用 &(label) 传入——裸传会 move 掉绑定（E0382，gzctpay）:
{out}"
    );
    assert!(
        !out.contains("parse::<i64>().unwrap_or(0)"),
        "旧的全串 i64 parse（NaN 冒充 0）不得回归:\n{out}"
    );
}

const PARSE_FLOAT_PREFIX: &str = r#"
async function main(fee) {
    return parseFloat(fee);
}
"#;

#[test]
fn parse_float_emission_delegates_to_jsrt() {
    let out = translate("func/parse_float_prefix.js", PARSE_FLOAT_PREFIX);
    assert!(
        out.contains("jsrt::misc::parse_float("),
        "parseFloat 应委托 jsrt::misc::parse_float（前缀解析）:
{out}"
    );
    // 动态 JSON 叶子（fee）是临时 &str 表达式，应裸传——`&(..)` 包裹是
    // clippy useless_borrow（c98 实证 125 头，仅 String 绑定才负载借用）。
    assert!(
        out.contains("parse_float(fee.as_str().unwrap_or(\"\"))"),
        "JSON 叶子参数应裸传临时表达式:
{out}"
    );
    assert!(
        !out.contains(".parse::<f64>().unwrap_or(f64::NAN)"),
        "旧的全串 parse（前缀垃圾误报 NaN）不得回归:\n{out}"
    );
}

// C1（字符串方法族审计批，2026-11-27）：indexOf/lastIndexOf 返回**字符单元**
// 偏移（与 substring/slice 的 chars 基准一致）。字节偏移在 CJK 上必错
// （1 个汉字 = 3 字节 = 1 码元），语料可达：
// `processedExample.substring(processedExample.indexOf("】") + 1)`。
const INDEX_OF_UNITS: &str = r#"
async function main(remark) {
    const a = remark.indexOf("】");
    const b = remark.lastIndexOf(".");
    return a + b;
}
"#;

#[test]
fn string_index_emissions_use_char_units() {
    let out = translate("func/index_units.js", INDEX_OF_UNITS);
    assert!(
        out.contains("jsrt::misc::index_of_units("),
        "indexOf 应委托 jsrt::misc::index_of_units（字符单元偏移）:\n{out}"
    );
    assert!(
        out.contains("jsrt::misc::last_index_of_units("),
        "lastIndexOf 应委托 jsrt::misc::last_index_of_units（字符单元偏移）:\n{out}"
    );
    assert!(
        !out.contains(".find(") && !out.contains(".rfind("),
        "字节偏移 find/rfind 不得回归（CJK 下与 chars 基准错位）:\n{out}"
    );
}

// trim 走 JS TrimString 集（U+FEFF 要 trim、U+0085 不 trim），Rust
// `str::trim` 两个方向都不同。
const TRIM_JS_SET: &str = r#"
async function main(name) {
    return name.trim();
}
"#;

#[test]
fn string_trim_uses_js_whitespace_set() {
    let out = translate("func/trim_js.js", TRIM_JS_SET);
    assert!(
        out.contains("jsrt::misc::js_trim("),
        "trim 应委托 jsrt::misc::js_trim（JS TrimString 集）:\n{out}"
    );
    assert!(
        !out.contains(".trim()"),
        "Rust str::trim 不得回归（BOM/U+0085 两个方向都不同）:\n{out}"
    );
}

// slice(start>end) 是空串（ES 不交换边界）；旧发射按 substring 语义交换，
// 会返回内区间。substring 的交换保留（ES 要求）。
const SLICE_INVERTED: &str = r#"
async function main(name) {
    const a = 3;
    const b = 1;
    const cut = name.slice(a, b);
    const sub = name.substring(b, a);
    return cut + sub;
}
"#;

#[test]
fn string_slice_does_not_swap_bounds() {
    let out = translate("func/slice_inverted.js", SLICE_INVERTED);
    assert!(
        out.contains("saturating_sub"),
        "slice 应发 saturating_sub（start>end → 空，不交换）:\n{out}"
    );
    assert!(
        !out.contains("(__sl_b, __sl_a)"),
        "slice 边界交换不得回归（ES slice 不做 substring 式交换）:\n{out}"
    );
    assert!(
        out.contains("(__sub_b, __sub_a)"),
        "substring 的 start>end 交换是 ES 语义，必须保留:\n{out}"
    );
}

// padStart 用 format! 定宽右对齐：宽度按字符数（BMP 与 UTF-16 码元一致），
// 语料 100% `padStart(2, "0")` 日期补零。
const PAD_START_ZERO: &str = r#"
async function main(month) {
    return month.padStart(2, "0");
}
"#;

#[test]
fn pad_start_emission_is_fill_width_format() {
    let out = translate("func/pad_start.js", PAD_START_ZERO);
    assert!(
        out.contains("{:0>width$}"),
        "padStart 应发 `{{:0>width$}}` 右对齐定宽:\n{out}"
    );
}

// 批 C 其余方法的发射形态钉子（一个探针覆盖 charAt/charCodeAt/substring/
// upper/lower/startsWith/endsWith/includes/localeCompare/toFixed/repeat/
// replaceAll/hasOwnProperty）。断言只钉语义承重形态，不钉排版。
const STRING_FAMILY_SHAPES: &str = r#"
async function main(name) {
    const c = name.charAt(0);
    const code = name.charCodeAt(0);
    const sub = name.substring(1, 3);
    const up = name.toUpperCase();
    const low = name.toLowerCase();
    const st = name.startsWith("A");
    const en = name.endsWith("Z");
    const inc = name.includes("b");
    const cmp = "a".localeCompare("b");
    const fixed = (1.5).toFixed(2);
    const rep = "-".repeat(3);
    const nul = name.replaceAll("a", "b");
    const own = name.hasOwnProperty("k");
    return [c, code, sub, up, low, st, en, inc, cmp, fixed, rep, nul, own];
}
"#;

#[test]
fn batch_c_string_family_emission_shapes() {
    let out = translate("func/string_family.js", STRING_FAMILY_SHAPES);
    for (shape, what) in [
        ("chars().nth(", "charAt/charCodeAt 均按码点取位"),
        (".map(|c| c as u32 as i64)", "charCodeAt 取标量值"),
        (
            "(__sub_b, __sub_a)",
            "substring 的 start>end 交换是 ES 语义",
        ),
        (".to_uppercase()", "toUpperCase → str::to_uppercase"),
        (".to_lowercase()", "toLowerCase → str::to_lowercase"),
        (".starts_with(", "startsWith → str::starts_with"),
        (".ends_with(", "endsWith → str::ends_with"),
        (".contains(", "includes → str::contains"),
        (
            "std::cmp::Ordering::Less => -1i64",
            "localeCompare 返回符号 -1/0/1",
        ),
        ("{:.2}", "toFixed 精确度进 format! 槽"),
        (".repeat(", "repeat → str::repeat"),
        (".replace(", "replaceAll → str::replace（全部替换）"),
        (".is_some()", "hasOwnProperty → get(k).is_some()"),
    ] {
        assert!(out.contains(shape), "{what}（期望片段 `{shape}`）:\n{out}");
    }
}

// length / at：数组按元素计数（ES 23.1.4.1），字符串按码点计数
// （ES 22.1.4.1，BMP 与 UTF-16 码元一致）；at 只收字面量下标。
const LENGTH_AT_SHAPES: &str = r#"
async function main(name) {
    const xs = ["a", "b", "c"];
    const first = xs.at(0);
    const second = xs.at(1);
    const n = xs.length;
    const m = name.length;
    return [first, second, n, m];
}
"#;

#[test]
fn length_and_at_emission_shapes() {
    let out = translate("func/length_at.js", LENGTH_AT_SHAPES);
    assert!(
        out.contains(".first().cloned()"),
        "at(0) 应发 first().cloned():
{out}"
    );
    assert!(
        out.contains(".get(1).cloned()"),
        "at(1) 应发 get(1).cloned()（负下标归一形态未覆盖——语料无 at(-k)，只收字面量下标）:
{out}"
    );
    assert!(
        out.contains(".len() as i64"),
        "数组 length 应发元素计数:\n{out}"
    );
    assert!(
        out.contains("chars().count() as i64"),
        "字符串 length 应发码点计数（BMP = UTF-16 码元）:\n{out}"
    );
}

// D1（数组方法族审计批，2026-11-27）：15 个数组臂的发射形态合钉。
const ARRAY_FAMILY_SHAPES: &str = r#"
async function main(name) {
    const xs = ["10", "9", "8"];
    xs.push("7");
    const first = xs.shift();
    const n = xs.unshift("0");
    xs.splice(1, 1);
    const joined = xs.join(",");
    const plain = xs.join();
    const ys = ["b"];
    const merged = xs.concat(ys);
    const sorted = xs.sort();
    const byDate = xs.sort((a, b) => new Date(a) - new Date(b));
    const found = xs.find(d => d === "9");
    const anyYes = xs.some(d => d === "9");
    const allNo = xs.every(d => d === "9");
    const picked = xs.filter(d => d.startsWith("9"));
    const pos = xs.findIndex(d => d === "9");
    const m = xs.map(d => d.trim());
    const rows = [...name];
    const fm = rows.flatMap(r => String(r).split(","));
    const total = xs.reduce((a, b) => a + parseInt(b, 10), 0);
    return [first, n, joined, plain, merged, sorted, byDate, found, anyYes,
            allNo, picked, pos, m, fm, total, name];
}
"#;

#[test]
fn batch_d_array_family_emission_shapes() {
    let out = translate("func/array_family.js", ARRAY_FAMILY_SHAPES);
    for (shape, what) in [
        (".push(", "push 语句形态"),
        ("remove(0)", "shift 取首元素"),
        ("insert(__i, __v)", "unshift 升序插入"),
        ("remove(__i)", "splice 删除（字面量 1）"),
        (".join(\",\")", "join 分隔符（缺省亦为 \",\"）"),
        (".chain(", "concat VecStr 链"),
        ("sorted.sort()", "无比较器 sort（VecStr Ord）"),
        ("sort_by(", "带比较器 sort_by"),
        ("parse_date_ms", "日期差比较器 → parse_date_ms"),
        (".find(", "find"),
        (".any(", "some → any"),
        (".all(", "every → all"),
        (".filter(", "filter"),
        (".position(", "findIndex → position"),
        (".map(", "map"),
        ("flat_map(", "flatMap → flat_map"),
        (".fold(", "reduce → fold"),
    ] {
        assert!(out.contains(shape), "{what}（期望片段 `{shape}`）:\n{out}");
    }
}

// E1（Number 静态三件套审计批，2026-11-27）：isInteger / isSafeInteger /
// isNaN 的类型分臂形态。Num 臂按构造恒真/恒假（i64 不会是 NaN），语义敏感
// 位在 Float 臂（fract / is_finite / 2^53-1 界）。
const NUMBER_STATIC_SHAPES: &str = r#"
async function main(s) {
    const xs = ["10", "9"];
    const n = xs.length;
    const f = Number(s);
    const a = Number.isInteger(n);
    const b = Number.isInteger(f);
    const c = Number.isSafeInteger(f);
    const d = Number.isNaN(f);
    const e = Number.isFinite(f);
    return [a, b, c, d, e, n, f];
}
"#;

#[test]
fn batch_e_number_static_emission_shapes() {
    let out = translate("func/number_static.js", NUMBER_STATIC_SHAPES);
    for (shape, what) in [
        // Num 臂：i64 按构造恒为整数 -> 字面 true
        ("true", "isInteger Num 臂（i64 恒真）"),
        // Float 臂：JS 的整数性判定（NaN 比较恒 false）
        ("fract() == 0.0", "isInteger Float 臂"),
        // isSafeInteger Float 臂三段判定
        ("is_finite()", "isSafeInteger 排除 NaN/Inf"),
        ("9007199254740991.0", "isSafeInteger 2^53-1 上界"),
        // Number.isNaN Float 臂
        ("is_nan()", "Number.isNaN Float 臂"),
        // Number.isFinite Float 臂（Num 臂直接字面 true，与 isInteger 共用）
        ("(f).is_finite()", "Number.isFinite Float 臂"),
    ] {
        assert!(out.contains(shape), "{what}（期望片段 `{shape}`）:\n{out}");
    }
}

// E2（全局强转族审计批，2026-11-27）：Number(x) / String(x) / 全局 isNaN。
// 修复点：isNaN 的字符串臂不再发 `trim().parse()`（Rust 空白集，BOM/U+0085
// 与 JS TrimString 双向不同，且 "" 在 ToNumber 下是 0 不是 NaN），改为与
// Number(x) 同源的 str_to_js_number 委托。
const GLOBAL_COERCION_SHAPES: &str = r#"
async function main(s) {
    const t = String(s);
    const f = Number(t);
    const xs = ["a", "b"];
    const n = xs.length;
    const nanS = isNaN(t);
    const nanF = isNaN(f);
    const nanN = isNaN(n);
    const o = JSON.parse(t);
    const j = String(o);
    return [f, nanS, nanF, nanN, j, o];
}
"#;

#[test]
fn batch_e_global_coercion_emission_shapes() {
    let out = translate("func/global_coercion.js", GLOBAL_COERCION_SHAPES);
    for (shape, what) in [
        ("str_to_js_number(", "Number(x) 与 isNaN(字符串) 同源委托"),
        (".is_nan()", "isNaN 的 NaN 测试"),
        ("== 0", "全局 isNaN Num 臂（i64 日期哨兵模型）"),
        (
            ".as_str().map(|s| s.to_string()).unwrap_or_default()",
            "String(Json) 字符串叶提取",
        ),
    ] {
        assert!(out.contains(shape), "{what}（期望片段 `{shape}`）:\n{out}");
    }
    assert!(
        !out.contains(".trim().parse::<f64>()"),
        "isNaN 字符串臂的 Rust trim().parse 不得回归:\n{out}"
    );
}

// E3（Math 收尾审计批，2026-11-27）：max/min 的 i64 折叠与
// sin/cos/asin/sqrt 的 f64 方法形态。
const MATH_FAMILY_SHAPES: &str = r#"
async function main(s) {
    const f = parseFloat(s);
    const n = parseInt(s, 10);
    const r = Math.sqrt(f) + Math.sin(f) + Math.cos(f) + Math.asin(f);
    const big = Math.max(1, 2, n);
    const small = Math.min(1, 2, n);
    return [r, big, small];
}
"#;

#[test]
fn batch_e_math_family_emission_shapes() {
    let out = translate("func/math_family.js", MATH_FAMILY_SHAPES);
    for (shape, what) in [
        (".sqrt(", "sqrt → f64::sqrt"),
        (".sin(", "sin → f64::sin"),
        (".cos(", "cos → f64::cos"),
        (".asin(", "asin → f64::asin"),
        ("std::cmp::max(", "max 多参 i64 折叠"),
        ("std::cmp::min(", "min 多参 i64 折叠"),
    ] {
        assert!(out.contains(shape), "{what}（期望片段 `{shape}`）:\n{out}");
    }
}

// E4（Set/Map + Object.entries 审计批，2026-11-27）：setmap 全家族臂与
// Object.values/entries 静态臂的发射形态合钉。
const SETMAP_FAMILY_SHAPES: &str = r#"
async function main(s) {
    const m = new Map();
    m.set("k", "v");
    const got = m.get("k");
    const ok = m.has("k");
    m.delete("k");
    const ks = m.keys();
    const vs = m.values();
    const set = new Set(["a", "b", "a"]);
    set.add("c");
    const hasC = set.has("c");
    const size = set.size;
    const o = JSON.parse(s);
    const ov = Object.values(o);
    const oe = Object.entries(o);
    return [got, ok, ks, vs, hasC, size, ov, oe];
}
"#;

#[test]
fn batch_e_setmap_family_emission_shapes() {
    let out = translate("func/setmap_family.js", SETMAP_FAMILY_SHAPES);
    for (shape, what) in [
        // Map.set upsert（先查后插，插入序保留）
        ("let __k =", "Map.set 键槽"),
        ("push((__k, __v))", "Map.set 新键 push"),
        // Map.get：线性 find，缺键 None（JS undefined）
        (
            ".find(|(k, _)| *k == \"k\".to_string()).map(|(_, v)| v.clone())",
            "Map.get 线性查找",
        ),
        // Map.has：键存在性
        (
            ".iter().any(|(k, _)| *k == \"k\".to_string())",
            "Map.has 键测试",
        ),
        // Map.delete：retain 非匹配项
        (
            ".retain(|(k, _)| *k != \"k\".to_string())",
            "Map.delete retain",
        ),
        // keys / values 两列（插入序）
        (
            ".iter().map(|(k, _)| k.clone()).collect::<Vec<String>>()",
            "Map.keys 键列",
        ),
        (
            ".iter().map(|(_, v)| v.clone()).collect::<Vec<String>>()",
            "Map.values 值列",
        ),
        // Set.add：缺席才 push（去重）
        ("if !", "Set.add 去重守卫"),
        (".push(__e);", "Set.add push"),
        // Set.has：成员测试
        (".contains(", "Set.has contains"),
        // .size → len() as i64
        (".len() as i64", ".size → len() as i64"),
        // Object.values / Object.entries 静态臂
        (
            ".as_object().map_or(Vec::new(), |m| m.values().cloned().collect::<Vec<serde_json::Value>>())",
            "Object.values 值列",
        ),
        (
            "serde_json::Value::Array(vec![serde_json::Value::from(k.as_str()), v.clone()])",
            "Object.entries [k, v] 对",
        ),
    ] {
        assert!(out.contains(shape), "{what}（期望片段 `{shape}`）:\n{out}");
    }
}

// --------------------------------------------------------- 解构源借用绑定钉子
// 裸标识符解构源（routes_ab7e2 `const {operator, operator_name} = extra`）在
// JS 语义下不由解构消费——源局部在解构点之后仍可读。移动绑定
// `let __destructure_src: Value = extra;` 会 E0382（移动后借用）。

const DESTRUCT_LOCAL_SRC: &str = r#"
async function main(s) {
    const req = JSON.parse(s);
    const {operator, operator_name} = req;
    return {"op": operator, "data": req["data"], "name": operator_name};
}
"#;

#[test]
fn destructure_local_identifier_binds_a_borrow() {
    let out = translate("func/destructure_local.js", DESTRUCT_LOCAL_SRC);
    // 隐式源必须是 &Value 借用而非移动绑定
    assert!(
        out.contains(": &serde_json::Value = &req;"),
        "裸标识符解构源应绑定借用（&req）:\n{out}"
    );
    assert!(
        !out.contains(": serde_json::Value = req;"),
        "不得移动绑定源局部:\n{out}"
    );
    // 字段读取仍走 .get().cloned()（&Value 不变）
    assert!(
        out.contains(".get(\"operator\")"),
        "字段读取应保持 .get 形态:\n{out}"
    );
}

const DESTRUCT_CALL_SRC: &str = r#"
async function main(s) {
    const {operator} = JSON.parse(s);
    return {"op": operator};
}
"#;

#[test]
fn destructure_call_initializer_still_moves() {
    // 非裸标识符初始化（调用表达式临时值）保持移动绑定：调用结果
    // nothing else 引用，move 语义等价，且 `.await?` 形态不能借
    // （临时生命周期扩展不穿透 `?`）。
    let out = translate("func/destructure_call.js", DESTRUCT_CALL_SRC);
    assert!(
        !out.contains(": &serde_json::Value = &"),
        "非标识符初始化不得借（await? 临时会悬挂）:\n{out}"
    );
}

// ------------------------------------------------- A2 契约钉住暴露的发射缺口
// 2026-12-05 JSDoc @type 批次把构造根整根定型后，两条长期被弱字符串
// 默认掩盖的类型矛盾显形：
// 1) vec!["lit", str_var] 混合数组：String 成员必须借出（&var），
//    否则 &str 字面量与 String 无法统一推导（E0308）；
// 2) await 谓词 for-in 循环的 .cloned() 元素是 owned Value，
//    成员读必须 g(&t, ..) 真借（CardJsonOwned），CardJson 声明
//    发的 g(t, ..) 打头无双借（E0308）。

const MIXED_STR_VEC: &str = r#"
async function main(ctxObj) {
    const form_type = ctxObj["form_type"];
    const formulaV2 = ["order", "form_type", form_type];
    return {"f": formulaV2};
}
"#;

#[test]
fn mixed_str_vec_borrows_string_members() {
    let out = translate("func/mixed_vec.js", MIXED_STR_VEC);
    // String 变量成员借出，与 &str 字面量统一
    assert!(
        out.contains("&form_type"),
        "String 成员必须借出统一为 &str:\n{out}"
    );
}

// 第二族（2026-12-05 A2 批次同期）：json_search_await_fallback 的
// `.iter().cloned()` 迭代元素是 owned Value，谓词参数须声明
// CardJsonOwned（chain_card_json 发真借 g(&t, ..)）；原 CardJson 声明
// 发 g(t, ..) 打头无借——E0308。该路径需语料级语境
// （同文件 async helper + host 表），单文件 fixture 构造不出（unknown
// call / await_expression_position 均先失败），正确性由内网语料
// routes/164 全量重生成编译验证背书，此处以注释钉住契约。
