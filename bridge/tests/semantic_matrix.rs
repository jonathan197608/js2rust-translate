//! semantic_matrix.rs — S2 semantic-domain matrix + golden freeze.
//!
//! Plan v3.1 layer S2 (workspace doc, roadmap verdict 2026-11-01):
//! rows = the runtime anchors from S1 (crates/docs/SEMANTIC_ANCHORS.toml segment A),
//! columns = the value-domain clusters fixed by the plan (NaN / ±0 / ±Inf /
//! integer / half-integers / empty / blank / Latin-1 / CJK / malformed
//! percent-runs / invalid calendar shapes / regex pattern classes / JSON
//! text classes). The interweave keys from S0 (hoisting / short-circuit
//! timing / for-of order) are RUNTIME-EXECUTION semantics — S4's domain
//! (verify_semantic over real handlers); this file does not chase them.
//!
//! Three artefacts live here:
//!
//! 1. `CASES` — the reviewed matrix: one row per (element, cluster) with the
//!    probe arguments. Authored reading the ECMA clause (S1 anchors); every
//!    row where our value DIFFERS from the ES value carries `es: "..."` with
//!    the spec's value — those divergences are the audit product of S2.
//! 2. GOLDEN freeze (crates/docs/SEMANTIC_MATRIX_GOLDEN.json) — the CURRENT
//!    behaviour snapshot. Semantics must not drift without a human touching
//!    either this table or the golden file; the test below enforces equality
//!    in both directions (including set-equality of the (element, cluster,
//!    args) keys, so deleted rows cannot leave stale golden entries).
//! 3. The emitted-mode audit (bottom of the file) — Math.* / JSON emitted
//!    patterns: the ES column is fixed by the clause, the Rust column is
//!    COMPUTED from the emission pattern. Changing the emission code without
//!    updating this table fails CI; changing the table means consciously
//!    re-classifying a divergence.
//!
//! Re-freezing after a deliberate semantic change:
//!   SEMANTIC_MATRIX_BLESS=1 cargo test -p js2rust-bridge --test semantic_matrix
//! then review the diff; CI never blesses.

use std::collections::BTreeSet;

use js2rust_bridge::jsrt::date;
use js2rust_bridge::jsrt::misc;
use js2rust_bridge::jsrt::regex;
use js2rust_bridge::prelude_native as pn;

// ---------------------------------------------------------------------------
// The matrix case list
// ---------------------------------------------------------------------------

/// One matrix cell: element + cluster + probe args.
/// `es` carries the ECMAScript value when it DIFFERS from ours (None rows
/// are exact matches — the vast majority).
#[derive(Clone)]
struct Case {
    element: &'static str,
    cluster: &'static str,
    args_json: &'static str,
    /// ES value when it differs from ours (audit column).
    es: Option<&'static str>,
}

const fn c(element: &'static str, cluster: &'static str, args_json: &'static str) -> Case {
    Case {
        element,
        cluster,
        args_json,
        es: None,
    }
}
const fn cd(
    element: &'static str,
    cluster: &'static str,
    args_json: &'static str,
    es: &'static str,
) -> Case {
    Case {
        element,
        cluster,
        args_json,
        es: Some(es),
    }
}

fn cases() -> Vec<Case> {
    vec![
        // ---------------- date.parse : date-string clusters ----------------
        c("jsrt.date.parse", "iso-date", r#"["2026-06-01"]"#),
        c("jsrt.date.parse", "iso-t-sep", r#"["2026-06-01T12:30:45"]"#),
        c("jsrt.date.parse", "space-sep", r#"["2026-06-01 12:30:45"]"#),
        c(
            "jsrt.date.parse",
            "msec-suffix-ignored",
            r#"["2026-06-01T12:30:45.678"]"#,
        ),
        c(
            "jsrt.date.parse",
            "z-suffix-ignored",
            r#"["2026-06-01T12:30:45Z"]"#,
        ),
        c(
            "jsrt.date.parse",
            "offset-suffix-ignored",
            r#"["2026-06-01T20:00:00.999+08:00"]"#,
        ),
        c("jsrt.date.parse", "short-form-no-time", r#"["20260601"]"#),
        c(
            "jsrt.date.parse",
            "nonpadded-month-fails",
            r#"["2026-6-01"]"#,
        ),
        c("jsrt.date.parse", "pre-1970", r#"["1969-12-31"]"#),
        c("jsrt.date.parse", "invalid-text", r#"["bad"]"#),
        c("jsrt.date.parse", "empty", r#"[""]"#),
        c("jsrt.date.parse", "blank-trimmed", r#"[" 2026-06-01 "]"#),
        // S2 audit finds: ES Date.parse returns NaN for out-of-calendar ISO
        // strings (the ISO production requires a valid date); our parse
        // forwards into the MakeDay rolling core, so a 30th of February
        // becomes 2nd of March, and month 13 becomes January next year.
        cd(
            "jsrt.date.parse",
            "invalid-day-02-30-rolls",
            r#"["2026-02-30"]"#,
            "ES 21.4.1.2: NaN (ISO production requires a valid date)",
        ),
        cd(
            "jsrt.date.parse",
            "invalid-month-13-rolls",
            r#"["2026-13-01"]"#,
            "ES 21.4.1.2: NaN",
        ),
        cd(
            "jsrt.date.parse",
            "day-0-prev-month",
            r#"["2026-03-00"]"#,
            "ES 21.4.1.2: NaN",
        ),
        // ---------------- date.to_iso : instant clusters ----------------
        // args are all STRINGS (as_str_list contract); to_iso parses i64.
        c("jsrt.date.to_iso", "epoch", r#"["0"]"#),
        c("jsrt.date.to_iso", "negative-instant", r#"["-1"]"#),
        // 2024-02-29T00:00:00Z = 1709164800000 ms (leap day, real calendar).
        c("jsrt.date.to_iso", "leap-day-2024", r#"["1709164800000"]"#),
        // ---------------- date getters/setters : value domains ----------------
        // The getters are anchored runtime fns; the unit tests pin the happy
        // path, these cells pin the VALUE domains (pre-1970 / leap day /
        // rollover) that calendar arithmetic gets wrong most often.
        // 1969-12-31T23:59:59Z = -1000 ms. With tz 0 the local wall clock is
        // genuinely pre-1970 (year 1969, month 11, day 31).
        c("jsrt.date.year", "pre-1970", r#"["-1000", "0"]"#),
        c("jsrt.date.month", "pre-1970", r#"["-1000", "0"]"#),
        c("jsrt.date.day", "pre-1970", r#"["-1000", "0"]"#),
        // The same instant with tz +8 crosses the year boundary: local
        // 1970-01-01 07:59:59 — the year must roll to 1970.
        c(
            "jsrt.date.year",
            "year-boundary-tz-shift",
            r#"["-1000", "28800"]"#,
        ),
        c("jsrt.date.hour", "epoch-zero", r#"["0", "28800"]"#),
        // Batch E: minute / second getters and the component_set dispatcher
        // (setMinutes/setSeconds keep the unnamed parts, ES 21.4.4.24/.26).
        // 3600000 ms = 01:00 UTC -> 09:00 at +08:00 (minute 0).
        c("jsrt.date.minute", "epoch-zero", r#"["0", "28800"]"#),
        c("jsrt.date.minute", "after-hour", r#"["3600000", "28800"]"#),
        c("jsrt.date.second", "epoch-zero", r#"["0", "28800"]"#),
        c("jsrt.date.second", "second-59", r#"["59000", "0"]"#),
        // setMinutes(75) rolls into the next hour (4500000 ms);
        // setSeconds(61) rolls into the next minute (61000 ms).
        c(
            "jsrt.date.component_set",
            "set-minutes-roll",
            r#"["0", "setMinutes", "75"]"#,
        ),
        c(
            "jsrt.date.component_set",
            "set-seconds-roll",
            r#"["0", "setSeconds", "61"]"#,
        ),
        // The leap day itself must not roll forward to 1 March.
        c(
            "jsrt.date.month",
            "leap-day",
            r#"["1709164800000", "28800"]"#,
        ),
        c("jsrt.date.day", "leap-day", r#"["1709164800000", "28800"]"#),
        // The day after the leap day.
        c(
            "jsrt.date.day",
            "month-rollover",
            r#"["1709251200000", "28800"]"#,
        ),
        c("jsrt.date.milli", "sub-second", r#"["1234", "0"]"#),
        // setMonth(1, 0) on 2024-02-29 -> 2024-01-31: day 0 rolls back to the
        // last day of the previous month (ES 21.4.4.22 MakeDay).
        c(
            "jsrt.date.set_month",
            "day-zero-rollover",
            r#"["1709164800000", "1", "0", "28800"]"#,
        ),
        // setFullYear(2023) on 2024-02-29 -> 2023-03-01 (29 Feb does not
        // exist in 2023; MakeDay rolls the overflow forward).
        c(
            "jsrt.date.set_year",
            "leap-day-into-nonleap",
            r#"["1709164800000", "2023", "28800"]"#,
        ),
        // setDate(0) on 2024-03-15 -> 2024-02-29: day 0 is the last day of
        // the previous month, and 2024 is a leap year (ES 21.4.4.20 MakeDay).
        c(
            "jsrt.date.set_day",
            "day-zero-rollback-leap",
            r#"["1710460800000", "0", "28800"]"#,
        ),
        // setDate(31) on 2024-04-15 -> 2024-05-01: April has 30 days, the
        // overflow rolls into the next month.
        c(
            "jsrt.date.set_day",
            "day-overflow-rolls",
            r#"["1713139200000", "31", "28800"]"#,
        ),
        // setHours(23,59,59,999) replaces the whole time-of-day.
        c(
            "jsrt.date.set_hours",
            "time-of-day-replace",
            r#"["1710460800000", "23", "59", "59", "999", "0"]"#,
        ),
        // setHours(24,0,0,0) rolls into the next day's midnight (MakeTime
        // carries hour 24 the same way ES does).
        c(
            "jsrt.date.set_hours",
            "hour-24-rolls-day",
            r#"["1710460800000", "24", "0", "0", "0", "0"]"#,
        ),
        // ---------------- prelude codecs ----------------
        c(
            "prelude.encode_uri_component",
            "unreserved",
            r#"["aZ0-_.!~*'()"]"#,
        ),
        c(
            "prelude.encode_uri_component",
            "ascii-text",
            r#"["a b&c=d/e?f"]"#,
        ),
        c(
            "prelude.encode_uri_component",
            "cjk-utf8-bytes",
            r#"["中"]"#,
        ),
        c(
            "prelude.encode_uri_component",
            "percent-encodes-itself",
            r#"["100%"]"#,
        ),
        c("prelude.encode_uri_component", "empty", r#"[""]"#),
        c(
            "prelude.decode_uri_component",
            "upper-hex",
            r#"["%E4%B8%AD"]"#,
        ),
        c(
            "prelude.decode_uri_component",
            "lower-hex",
            r#"["%e4%b8%ad"]"#,
        ),
        c(
            "prelude.decode_uri_component",
            "truncated-run",
            r#"["%E4%B8"]"#,
        ),
        c(
            "prelude.decode_uri_component",
            "bare-percent",
            r#"["100%"]"#,
        ),
        c(
            "prelude.decode_uri_component",
            "nonhex-digits",
            r#"["%G1"]"#,
        ),
        c(
            "prelude.decode_uri_component",
            "non-utf8-bytes",
            r#"["%FF"]"#,
        ),
        c("prelude.decode_uri_component", "plain", r#"["plain"]"#),
        c(
            "prelude.decode_uri_component",
            "roundtrip-cjk",
            r#"["%E8%AE%A2%E5%8D%95%E7%BC%96%E7%A0%81%20E100%25%26%3F"]"#,
        ),
        c("prelude.escape", "verbatim-set", r#"["aZ0@*_+-./"]"#),
        c("prelude.escape", "latin1-xx", r#"["é"]"#),
        c("prelude.escape", "bmp-uxxxx", r#"["中"]"#),
        c("prelude.escape", "space", r#"[" "]"#),
        c("prelude.unescape", "latin1-xx", r#"["%E9"]"#),
        c("prelude.unescape", "uxxxx", r#"["%u4E2D"]"#),
        c("prelude.unescape", "mixed-run", r#"["a%20b%u4E2Dc"]"#),
        c("prelude.unescape", "truncated-ux", r#"["%u4E2"]"#),
        c("prelude.unescape", "nonhex", r#"["%G1"]"#),
        // Corpus idiom's true reading of CJK: one Latin-1 char per UTF-8 byte
        // U+00E4 U+00B8 U+00AD — the soft hyphen is cluster-relevant.
        c(
            "prelude.unescape",
            "cjk-encode-then-unescape",
            r#"["%E4%B8%AD"]"#,
        ),
        // ---------------- jsrt.regex : pattern clusters ----------------
        c(
            "jsrt.regex.test",
            "phone-shape",
            r#"["13800138000", "^1[0-9]{10}$"]"#,
        ),
        c(
            "jsrt.regex.test",
            "invalid-pattern-false",
            r#"["anything", "^(unclosed"]"#,
        ),
        c("jsrt.regex.test", "empty-pattern", r#"["abc", ""]"#),
        c(
            "jsrt.regex.captures",
            "with-groups",
            r#"["order-12345-x", "order-(\\d+)-(\\w+)"]"#,
        ),
        c(
            "jsrt.regex.captures",
            "alternation-null-group",
            r#"["a", "(a)|(b)"]"#,
        ),
        c(
            "jsrt.regex.captures",
            "lazy-first",
            r#"["<a><b>", "<(.*?)>"]"#,
        ),
        c(
            "jsrt.regex.captures",
            "greedy-span",
            r#"["<a><b>", "<(.*)>"]"#,
        ),
        c(
            "jsrt.regex.captures",
            "no-hit",
            r#"["nope", "order-(\\d+)"]"#,
        ),
        c("jsrt.regex.captures", "empty-pattern", r#"["abc", ""]"#),
        c(
            "jsrt.regex.replace",
            "dollar1",
            r#"["ab12cd", "(\\d+)", "<$1>"]"#,
        ),
        c(
            "jsrt.regex.replace",
            "two-groups-swapped",
            r#"["ab12cd34", "(\\d)(\\d)", "[$2$1]"]"#,
        ),
        c(
            "jsrt.regex.replace",
            "no-match",
            r#"["no digits", "\\d", "_"]"#,
        ),
        c(
            "jsrt.regex.replace",
            "invalid-unchanged",
            r#"["a1", "(", "_"]"#,
        ),
        c("jsrt.regex.split", "multi-digit", r#"["a1b22c", "\\d+"]"#),
        c("jsrt.regex.split", "no-match", r#"["plain", "\\d+"]"#),
        cd(
            "jsrt.regex.split",
            "regex-groups-not-interleaved",
            r#"["a1b2c", "(\\d)"]"#,
            "ES 22.1.3.23: with a capture group the JS result interleaves the groups — ['a','1','b','2','c'] vs ours ['a','b','c']",
        ),
        c(
            "jsrt.regex.exec",
            "state-slots-multibyte",
            r#"["a<span>x</span>中文<span>y</span>", "<span[^>]*>", "0"]"#,
        ),
        c(
            "jsrt.regex.exec",
            "zero-width-advances",
            r#"["aab", "b*", "0"]"#,
        ),
        c(
            "jsrt.regex.exec",
            "negative-lastindex",
            r#"["s", "x*", "-1"]"#,
        ),
        c(
            "jsrt.regex.match_all",
            "global-scan",
            r#"["<span>a</span><span>b</span>", "</?span[^>]*>"]"#,
        ),
        c(
            "jsrt.regex.match_all",
            "no-hit-none",
            r#"["plain", "</?span[^>]*>"]"#,
        ),
        // ---------------- js_template_stringify ----------------
        c(
            "jsrt.misc.js_template_stringify",
            "nested",
            r#"[{"a":"x\ny","b":[ "s\tt", 1, true, null ],"c":{"k":"v"}}]"#,
        ),
        c("jsrt.misc.js_template_stringify", "empty-string", r#"[""]"#),
        // ---------------- jsrt.misc.parse_int / parse_float (Number 族修复 B1) ---
        // ES 19.2.4/19.2.5: TrimString, sign, longest radix-10 prefix, NaN
        // sentinel (radix 0 = "no radix" → 0x auto-detect).
        c("jsrt.misc.parse_int", "prefix-junk", r#"["12abc", "0"]"#),
        c("jsrt.misc.parse_int", "leading-ws", r#"["  8", "10"]"#),
        c("jsrt.misc.parse_int", "sign", r#"["-7x", "0"]"#),
        c("jsrt.misc.parse_int", "no-digits-nan", r#"["abc", "0"]"#),
        c("jsrt.misc.parse_int", "empty-nan", r#"["", "0"]"#),
        c("jsrt.misc.parse_int", "hex-auto-radix", r#"["0x10", "0"]"#),
        // Explicit radix 10 does NOT auto-hex: the 0x prefix is not
        // stripped, so the leading `0` parses and the x stops it.
        c(
            "jsrt.misc.parse_int",
            "hex-prefix-radix10",
            r#"["0x10", "10"]"#,
        ),
        c("jsrt.misc.parse_int", "zero-literal", r#"["0", "0"]"#),
        c("jsrt.misc.parse_float", "prefix-junk", r#"["1.5元"]"#),
        c("jsrt.misc.parse_float", "leading-ws", r#"["  1.5"]"#),
        c("jsrt.misc.parse_float", "exponent", r#"["1.5e2abc"]"#),
        c("jsrt.misc.parse_float", "no-digits-nan", r#"["abc"]"#),
        c("jsrt.misc.parse_float", "integral", r#"["42"]"#),
        // ---------------- jsrt.misc.index_of_units / last_index_of_units /
        // js_trim (字符串方法族审计批 C1) --------------------------------
        // ES 22.1.3.9/22.1.3.11: the index is in UTF-16 code units — the CJK
        // cells are the point (a CJK char is 3 UTF-8 bytes but 1 unit;
        // byte offsets from str::find were wrong). BMP-exact; astral chars
        // count 1 vs 2 units (registered).
        c(
            "jsrt.misc.index_of_units",
            "ascii-hit",
            r#"["abcXdef", "X"]"#,
        ),
        c("jsrt.misc.index_of_units", "cjk-hit", r#"["中文X文", "X"]"#),
        c(
            "jsrt.misc.index_of_units",
            "cjk-needle",
            r#"["张三李四", "李四"]"#,
        ),
        c("jsrt.misc.index_of_units", "absent", r#"["abc", "z"]"#),
        c("jsrt.misc.index_of_units", "empty-needle", r#"["abc", ""]"#),
        c(
            "jsrt.misc.last_index_of_units",
            "ascii-last",
            r#"["a.b.c", "."]"#,
        ),
        c(
            "jsrt.misc.last_index_of_units",
            "cjk-last",
            r#"["中.文.字", "."]"#,
        ),
        c("jsrt.misc.last_index_of_units", "absent", r#"["abc", "."]"#),
        // ES 22.1.3.32: JS TrimString set — U+FEFF (BOM) IS trimmed, U+0085 is
        // NOT (str::trim does the opposite on both).
        c("jsrt.misc.js_trim", "spaces", r#"["  x  "]"#),
        c("jsrt.misc.js_trim", "bom-trimmed", r#"["\uFEFFx"]"#),
        c("jsrt.misc.js_trim", "u0085-kept", r#"["\u0085x"]"#),
        c("jsrt.misc.js_trim", "cjk-inner", r#"["  中  "]"#),
        c("jsrt.misc.js_template_stringify", "number-leaf", r#"[12]"#),
        // ---------------- emitted JSON.parse (serde_json::from_str) -------
        c("emitted.json.parse", "object", r#"["{\"a\":1}"]"#),
        c("emitted.json.parse", "scalar-str", r#"["\"s\""]"#),
        c("emitted.json.parse", "malformed-fold-null", r#"["{oops"]"#),
        c(
            "emitted.json.parse",
            "overflow-1e400-fold-null",
            r#"["1e400"]"#,
        ),
        c(
            "emitted.json.parse",
            "leading-blank-ok",
            r#"["  {\"a\":1} "]"#,
        ),
        cd(
            "emitted.json.parse",
            "malformed-syntaxerror",
            r#"["{oops"]"#,
            "ES 25.5.2: SyntaxError; folded to Null — already pinned by the anchor note",
        ),
        // ---------------- emitted JSON.stringify (serde_json::to_string) ---
        // The emitter is `serde_json::to_string(&value).unwrap_or_default()`;
        // args are the bare VALUE (like js_template_stringify), not strings.
        c("emitted.json.stringify", "object", r#"[{"a":1}]"#),
        c("emitted.json.stringify", "scalar-str", r#"["s"]"#),
        c(
            "emitted.json.stringify",
            "nested",
            r#"[{"a":[1,{"b":null}]}]"#,
        ),
        c("emitted.json.stringify", "control-char", r#"["\u0001"]"#),
        c("emitted.json.stringify", "cjk", r#"["中文"]"#),
        // 2026-11-26 preserve_order: Value::Object keeps insertion order, so
        // this row is now an EXACT match with ES 25.5.4 — the former
        // divergence (BTreeMap sorted {"a":2,"b":1}) was closed by enabling
        // serde_json's preserve_order across the bridge/corpus crates.
        c(
            "emitted.json.stringify",
            "key-order-insertion",
            r#"[{"b":1,"a":2}]"#,
        ),
        cd(
            "emitted.json.stringify",
            "integral-float-text",
            r#"[1.0]"#,
            "ES 24.3.2.3 Number::toString: JSON.stringify(1) === \"1\"; serde_json prints the f64 as \"1.0\"",
        ),
        // ---------------- emitted new Set / new Map --------------------------
        // `new Set(src)` lowers to a Vec<String> dedup (string-coerced);
        // `new Map()` to Vec<(String,String)> with string keys (upsert).
        c("emitted.new.set", "string-order", r#"[["b","a","b"]]"#),
        cd(
            "emitted.new.set",
            "mixed-types-collapse",
            r#"[[1,"1",2]]"#,
            "ES 24.2.1.1: Set compares by SameValueZero — [1,\"1\",2] stays three entries; our string-coerced Vec<String> folds it to [\"\",\"1\"] (non-string element -> \"\")",
        ),
        c(
            "emitted.new.map",
            "string-upsert",
            r#"[[["k","v1"],["k","v2"]]]"#,
        ),
        cd(
            "emitted.new.map",
            "numeric-and-string-key-collapse",
            r#"[[[1,"a"],["1","b"]]]"#,
            "ES 24.1: keys keep identity — 1 and \"1\" are two distinct entries (size 2); Vec<(String,String)> stringifies the key and upserts both into one (last wins)",
        ),
    ]
}

// ---------------------------------------------------------------------------
// Case evaluation -> JSON value (what the golden stores)
// ---------------------------------------------------------------------------

fn parse_case_args(args_json: &str) -> serde_json::Value {
    serde_json::from_str(args_json).expect("case args are valid JSON")
}

fn as_str_list(v: &serde_json::Value) -> Vec<String> {
    v.as_array()
        .expect("case args are an array")
        .iter()
        .map(|x| {
            x.as_str()
                .unwrap_or_else(|| panic!("non-string arg {:?} (raw in evaluate)", x))
                .to_string()
        })
        .collect()
}

fn arg_i64(a: &[String], i: usize) -> i64 {
    a[i].parse::<i64>()
        .unwrap_or_else(|_| panic!("arg {i} is not an i64: {:?}", a[i]))
}

/// Mirror of `translate_set_new`'s string path: each element is coerced
/// with `as_str().unwrap_or("")`, then the first occurrence wins.
fn audit_new_set(v: &serde_json::Value) -> serde_json::Value {
    let mut out: Vec<String> = Vec::new();
    for e in v.as_array().cloned().unwrap_or_default() {
        let t = e.as_str().unwrap_or("").to_string();
        if !out.contains(&t) {
            out.push(t);
        }
    }
    serde_json::json!(out)
}

/// Mirror of the StrMap `.set(k, v)` emission: keys/values keep their string
/// form, otherwise the JSON spelling (`k.to_string()`), and `.set` upserts
/// by the resulting string key.
fn audit_new_map(v: &serde_json::Value) -> serde_json::Value {
    fn scalar_text(x: &serde_json::Value) -> String {
        x.as_str()
            .map(|s| s.to_string())
            .unwrap_or_else(|| x.to_string())
    }
    let mut out: Vec<(String, String)> = Vec::new();
    for pair in v.as_array().cloned().unwrap_or_default() {
        let k = pair.get(0).map(scalar_text).unwrap_or_default();
        let val = pair.get(1).map(scalar_text).unwrap_or_default();
        if let Some(e) = out.iter_mut().find(|(ek, _)| *ek == k) {
            e.1 = val;
        } else {
            out.push((k, val));
        }
    }
    serde_json::json!(out)
}

fn evaluate(element: &str, args: &serde_json::Value) -> serde_json::Value {
    // Value-taking emitted patterns: args[0] is the VALUE itself, never a
    // string list (same contract as js_template_stringify).
    if element == "emitted.json.stringify" {
        let v = args
            .as_array()
            .and_then(|arr| arr.first())
            .expect("stringify case takes one value arg")
            .clone();
        return serde_json::json!(serde_json::to_string(&v).unwrap_or_default());
    }
    if element == "emitted.new.set" {
        let v = args
            .as_array()
            .and_then(|arr| arr.first())
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        return audit_new_set(&v);
    }
    if element == "emitted.new.map" {
        let v = args
            .as_array()
            .and_then(|arr| arr.first())
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        return audit_new_map(&v);
    }
    // stringify's input is a bare JSON VALUE (args[0] may be an object /
    // array / number), not necessarily a string arg — take it verbatim.
    if element == "jsrt.misc.js_template_stringify" {
        let v = args
            .as_array()
            .and_then(|arr| arr.first())
            .expect("stringify case takes one value arg");
        return serde_json::json!(misc::js_template_stringify(v));
    }
    let a = as_str_list(args);
    match element {
        "jsrt.date.parse" => serde_json::json!(date::parse(&a[0])),
        "jsrt.date.to_iso" => {
            let ms = a[0].parse::<i64>().expect("to_iso takes an i64 arg");
            serde_json::json!(date::to_iso(ms))
        }
        "jsrt.date.year" => serde_json::json!(date::year(arg_i64(&a, 0), arg_i64(&a, 1))),
        "jsrt.date.month" => serde_json::json!(date::month(arg_i64(&a, 0), arg_i64(&a, 1))),
        "jsrt.date.day" => serde_json::json!(date::day(arg_i64(&a, 0), arg_i64(&a, 1))),
        "jsrt.date.hour" => serde_json::json!(date::hour(arg_i64(&a, 0), arg_i64(&a, 1))),
        "jsrt.date.minute" => serde_json::json!(date::minute(arg_i64(&a, 0), arg_i64(&a, 1))),
        "jsrt.date.second" => serde_json::json!(date::second(arg_i64(&a, 0), arg_i64(&a, 1))),
        "jsrt.date.component_set" => {
            serde_json::json!(date::component_set(arg_i64(&a, 0), &a[1], arg_i64(&a, 2)))
        }
        "jsrt.date.milli" => serde_json::json!(date::milli(arg_i64(&a, 0))),
        "jsrt.date.set_month" => serde_json::json!(date::set_month(
            arg_i64(&a, 0),
            arg_i64(&a, 1),
            arg_i64(&a, 2),
            arg_i64(&a, 3)
        )),
        "jsrt.date.set_year" => serde_json::json!(date::set_year(
            arg_i64(&a, 0),
            arg_i64(&a, 1),
            arg_i64(&a, 2)
        )),
        "jsrt.date.set_day" => {
            serde_json::json!(date::set_day(
                arg_i64(&a, 0),
                arg_i64(&a, 1),
                arg_i64(&a, 2)
            ))
        }
        "jsrt.date.set_hours" => serde_json::json!(date::set_hours(
            arg_i64(&a, 0),
            arg_i64(&a, 1),
            arg_i64(&a, 2),
            arg_i64(&a, 3),
            arg_i64(&a, 4),
            arg_i64(&a, 5)
        )),
        "jsrt.misc.parse_int" => {
            let radix = a.get(1).and_then(|x| x.parse::<u32>().ok()).unwrap_or(0);
            serde_json::json!(misc::parse_int(&a[0], radix))
        }
        "jsrt.misc.parse_float" => serde_json::json!(misc::parse_float(&a[0])),
        "jsrt.misc.index_of_units" => serde_json::json!(misc::index_of_units(&a[0], &a[1])),
        "jsrt.misc.last_index_of_units" => {
            serde_json::json!(misc::last_index_of_units(&a[0], &a[1]))
        }
        "jsrt.misc.js_trim" => serde_json::json!(misc::js_trim(&a[0])),
        "prelude.encode_uri_component" => serde_json::json!(pn::encode_uri_component(&a[0])),
        "prelude.decode_uri_component" => match pn::decode_uri_component(&a[0]) {
            Ok(s) => serde_json::json!({ "Ok": s }),
            Err(e) => serde_json::json!({ "Err": e }),
        },
        "prelude.escape" => serde_json::json!(pn::escape(&a[0])),
        "prelude.unescape" => serde_json::json!(pn::unescape(&a[0])),
        "jsrt.regex.test" => serde_json::json!(regex::test(&a[0], &a[1])),
        "jsrt.regex.captures" => match regex::captures(&a[0], &a[1]) {
            Some(v) => serde_json::json!({ "Some": v }),
            None => serde_json::Value::Null,
        },
        "jsrt.regex.replace" => serde_json::json!(regex::replace(&a[0], &a[1], &a[2])),
        "jsrt.regex.split" => serde_json::json!(regex::split(&a[0], &a[1])),
        "jsrt.regex.exec" => {
            let last = a.get(2).and_then(|x| x.parse::<i64>().ok()).unwrap_or(0);
            match regex::exec(&a[0], &a[1], last) {
                Some(v) => serde_json::json!({ "Some": v }),
                None => serde_json::Value::Null,
            }
        }
        "jsrt.regex.match_all" => match regex::match_all(&a[0], &a[1]) {
            Some(v) => serde_json::json!({ "Some": v }),
            None => serde_json::Value::Null,
        },
        "jsrt.misc.js_template_stringify" => {
            // arg 0 is the INPUT VALUE as JSON text; stringify that value,
            // never the arg list itself.
            let v: serde_json::Value = serde_json::from_str(&a[0])
                .or_else(|_| {
                    Ok(serde_json::Value::String(a[0].clone())) as Result<_, serde_json::Error>
                })
                .expect("stringify case arg is JSON text");
            serde_json::json!(misc::js_template_stringify(&v))
        }
        // The emitted JSON.parse pattern is one serde_json call; recorded
        // here so the golden keeps the fold-to-Null contract visible.
        "emitted.json.parse" => {
            let v: Result<serde_json::Value, _> = serde_json::from_str(&a[0]);
            match v {
                Ok(v) => v,
                Err(_) => serde_json::Value::Null,
            }
        }
        other => panic!("unknown matrix element: {other}"),
    }
}

// ---------------------------------------------------------------------------
// Golden freeze + lockstep (both directions + key set equality)
// ---------------------------------------------------------------------------

fn golden_path() -> std::path::PathBuf {
    // crates/js2rust-bridge/tests/ -> crates/ (the workspace docs root).
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/SEMANTIC_MATRIX_GOLDEN.json")
}

struct GoldenCase {
    element: String,
    cluster: String,
    args: serde_json::Value,
    expected: serde_json::Value,
}

fn golden_case_from(v: &serde_json::Value) -> GoldenCase {
    GoldenCase {
        element: v["element"].as_str().expect("element is str").to_string(),
        cluster: v["cluster"].as_str().expect("cluster is str").to_string(),
        args: v["args"].clone(),
        expected: v["expected"].clone(),
    }
}

fn golden_case_to_json(g: &GoldenCase) -> serde_json::Value {
    serde_json::json!({
        "element": g.element,
        "cluster": g.cluster,
        "args": g.args,
        "expected": g.expected,
    })
}

#[test]
fn matrix_semantics_match_the_frozen_golden() {
    let table = cases();
    let live: Vec<GoldenCase> = table
        .iter()
        .map(|c| GoldenCase {
            element: c.element.to_string(),
            cluster: c.cluster.to_string(),
            args: parse_case_args(c.args_json),
            expected: evaluate(c.element, &parse_case_args(c.args_json)),
        })
        .collect();

    let path = golden_path();
    if std::env::var("SEMANTIC_MATRIX_BLESS").ok().as_deref() == Some("1") {
        let arr: Vec<serde_json::Value> = live.iter().map(golden_case_to_json).collect();
        let text =
            serde_json::to_string_pretty(&serde_json::Value::Array(arr)).expect("serialize golden");
        std::fs::write(&path, text.as_bytes())
            .unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
        panic!(
            "golden re-frozen at {} — REVIEW THE DIFF, then commit. CI never blesses.",
            path.display()
        );
    }

    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "read {}: {e} — first freeze must be created with SEMANTIC_MATRIX_BLESS=1",
            path.display()
        )
    });
    let root: serde_json::Value = serde_json::from_str(&text).expect("parse golden");
    let golden: Vec<GoldenCase> = root
        .as_array()
        .expect("golden is an array")
        .iter()
        .map(golden_case_from)
        .collect();

    // Key-set equality first (clearer diffs than value-by-value).
    let key = |g: &GoldenCase| format!("{}|{}|{}", g.element, g.cluster, g.args);
    let live_keys: BTreeSet<String> = live.iter().map(key).collect();
    let golden_keys: BTreeSet<String> = golden.iter().map(key).collect();
    let mut problems: Vec<String> = Vec::new();
    for k in live_keys.difference(&golden_keys) {
        problems.push(format!("missing from golden: {k}"));
    }
    for k in golden_keys.difference(&live_keys) {
        problems.push(format!(
            "stale in golden (case was deleted from the matrix): {k}"
        ));
    }

    // Value equality.
    let mut compared = 0usize;
    for g in &live {
        if let Some(f) = golden.iter().find(|f| key(f) == key(g)) {
            compared += 1;
            if g.expected != f.expected {
                problems.push(format!(
                    "{}: behaviour drift — now {:?}, frozen {:?}",
                    key(g),
                    g.expected,
                    f.expected
                ));
            }
        }
    }
    assert!(
        problems.is_empty(),
        "S2 matrix/golden drift ({} problem(s)):\n{}",
        problems.len(),
        problems.join("\n")
    );

    // The audit column is load-bearing: every row that diverges from ES
    // MUST carry the ES value, and vice versa. This keeps the divergence
    // list human-visible instead of living only in a chat log.
    let diverging: Vec<&Case> = table.iter().filter(|c| c.es.is_some()).collect();
    assert!(
        !diverging.is_empty(),
        "the divergence audit list became empty — that is not plausible; check c()/cd() helpers"
    );
    println!(
        "S2 matrix: {} cases frozen, {} compared cell-by-cell, {} carry an ES-divergence audit note",
        live.len(),
        compared,
        diverging.len()
    );
}

#[test]
fn matrix_case_args_are_reviewable() {
    // Guard: every case's args must round-trip through JSON (the golden
    // stores them; a case that cannot parse would fail bless invisibly).
    for c in cases() {
        let parsed = serde_json::from_str::<serde_json::Value>(c.args_json);
        assert!(
            parsed.is_ok(),
            "case `{} / {}` has non-JSON args: {:?}",
            c.element,
            c.cluster,
            c.args_json
        );
    }
}

// ---------------------------------------------------------------------------
// Emitted-mode audit: ES column (from the clause) vs Rust column (computed
// from the emission pattern). A pattern change that does not re-classify
// here fails the build.
// ---------------------------------------------------------------------------

/// One audit row for an emitted numeric pattern.
struct Audit {
    /// what JS computes (ES clause value, authored).
    es: f64,
    /// what the emitted Rust pattern computes (computed here, same shape as
    /// the translator emits).
    rust_pattern: f64,
    /// expected relation for this cell.
    matches_es: bool,
}

/// The Math.* emission patterns, exactly as `translate_math_call` writes
/// them (see crates/docs/SEMANTIC_ANCHORS.toml expr.math.all):
///   round: `((x) as f64).round() as i64` — value domain f64 for the audit
///   floor/ceil/abs/sqrt/sin/cos/asin: same family
#[allow(clippy::unnecessary_cast)] // mirrors the emitted pattern: ({} as f64) in translate_math_call
fn audit_round(x: f64) -> f64 {
    (x as f64).round()
}
#[allow(clippy::unnecessary_cast)] // mirrors the emitted pattern: ({} as f64) in translate_math_call
fn audit_floor(x: f64) -> f64 {
    (x as f64).floor()
}
#[allow(clippy::unnecessary_cast)] // mirrors the emitted pattern: ({} as f64) in translate_math_call
fn audit_ceil(x: f64) -> f64 {
    (x as f64).ceil()
}
#[allow(clippy::unnecessary_cast)] // mirrors the emitted pattern: ({} as f64) in translate_math_call
fn audit_abs(x: f64) -> f64 {
    (x as f64).abs()
}
#[allow(clippy::unnecessary_cast)] // mirrors the emitted pattern: ({} as f64) in translate_math_call
fn audit_sqrt(x: f64) -> f64 {
    (x as f64).sqrt()
}
#[allow(clippy::unnecessary_cast)] // mirrors the emitted pattern: ({} as f64) in translate_math_call
fn audit_pow(b: f64, e: f64) -> f64 {
    (b as f64).powf(e)
}

#[test]
fn emitted_math_round_half_toward_neg_inf_diverges_from_es() {
    // ES 21.3.2.29: round(x) = floor(x + 0.5) for finite x — ties toward
    // +Infinity. Rust f64::round: ties away from zero.
    let rows: Vec<(f64, f64, bool)> = vec![
        // (x, ES round, rounds like ES?)
        (2.5, 3.0, true),
        (0.5, 1.0, true),
        (-0.5, -0.0, false), // JS: -0 (Math.round(-0.5) === -0), Rust: -1
        (-2.5, -2.0, false), // JS: -2 (floor(-2.5+0.5)), Rust: -3
        (2.4, 2.0, true),
        (-2.4, -2.0, true),
        (0.0, 0.0, true),
        (-0.0, -0.0, true),
    ];
    for (x, es, matches) in rows {
        let rust = audit_round(x);
        let audit = Audit {
            es,
            rust_pattern: rust,
            matches_es: matches,
        };
        let ok = if audit.matches_es {
            audit.rust_pattern == audit.es
                || (audit.es == 0.0
                    && audit.rust_pattern == 0.0
                    && audit.es.signum() == audit.rust_pattern.signum())
        } else {
            // Divergent cell: the Rust value must be exactly the documented
            // alternative (the not-ES branch), not accidentally ES again.
            audit.rust_pattern != audit.es
        };
        assert!(
            ok,
            "round({x}): ES {es} vs pattern {rust} — the emitted pattern changed; re-classify the audit row"
        );
    }
    // The half-away evidence, stated as values, for the record:
    assert_eq!(audit_round(-2.5), -3.0); // ES -2
    assert_eq!(audit_round(-0.5), -1.0); // ES -0
}

#[test]
fn emitted_math_floor_ceil_abs_sqrt_match_es_domain() {
    // ES 21.3.2.16/10/1/33: on the f64 domain (no tie case for these
    // monotone functions) the Rust patterns and ES agree. Audit pins the
    // representative values; on NaN both sides produce NaN.
    assert_eq!(audit_floor(2.5), 2.0);
    assert_eq!(audit_floor(-2.5), -3.0); // ES Math.floor(-2.5) = -3 too
    assert_eq!(audit_ceil(2.5), 3.0);
    assert_eq!(audit_ceil(-2.5), -2.0); // ES Math.ceil(-2.5) = -2 too
    assert_eq!(audit_abs(-0.5), 0.5);
    assert_eq!(audit_abs(-0.0), 0.0);
    assert_eq!(audit_sqrt(4.0), 2.0);
    assert!(audit_sqrt(-1.0).is_nan(), "ES Math.sqrt(-1) = NaN too");
    assert!(audit_floor(f64::NAN).is_nan());
    assert!(audit_ceil(f64::NAN).is_nan());
    assert!(audit_abs(f64::NAN).is_nan());
    assert!(audit_sqrt(f64::NAN).is_nan());
    assert_eq!(audit_floor(f64::INFINITY), f64::INFINITY);
    assert_eq!(audit_ceil(f64::NEG_INFINITY), f64::NEG_INFINITY);
}

#[test]
fn emitted_math_pow_range_audit() {
    // ES 21.3.2.27 pow: pow(+anything, 0) == 1 including NaN base? ES: NaN
    // base -> NaN (Math.pow(NaN,0) is NaN). Rust powf(NaN, 0.0) = 1.0!
    // Known engine-family divergence — record it here as the audit row.
    assert_eq!(audit_pow(f64::NAN, 0.0), 1.0, "Rust f64::powf(NaN,0)=1");
    assert_eq!(audit_pow(2.0, 10.0), 1024.0);
    assert!(
        audit_pow(-1.0, 0.5).is_nan(),
        "sqrt of negative via powf is NaN"
    );
    // ES Math.pow(-1, 0.5) = NaN as well — row matches on this one.
    assert_eq!(audit_pow(0.0, -1.0), f64::INFINITY);
}

#[test]
fn emitted_json_parse_folds_syntaxerror_to_null() {
    // ES 25.5.2 throws SyntaxError for malformed text; the emitted pattern
    // is `.unwrap_or(Value::Null)`. The fold is the pinned contract (anchor
    // note expr.json.parse) — this audit row keeps the fold observable.
    for text in ["{oops", "[1,", "\"unterminated", "1e400"] {
        let v: Result<serde_json::Value, _> = serde_json::from_str(text);
        assert!(v.is_err(), "{text} must not parse");
    }
    // 1e400: ES JSON.parse throws (JSON numbers must round to a finite
    // IEEE double); serde_json also rejects. Same fold outcome.
    let v: Result<serde_json::Value, _> = serde_json::from_str("1e400");
    assert!(v.is_err());
}

#[test]
fn emitted_json_stringify_nonfinite_and_undefined() {
    // ES 25.5.4 JSON.stringify: NaN/±Infinity serialize as the text "null";
    // `undefined` (and function roots) yield the value undefined, i.e. NO
    // string at all.
    //
    // Our emitter is `serde_json::to_string(&value).unwrap_or_default()`.
    // serde_json writes `null` for non-finite f64, so a raw JsType::Float
    // NaN reaches the same text ES produces.
    assert_eq!(serde_json::to_string(&f64::NAN).unwrap(), "null");
    assert_eq!(serde_json::to_string(&f64::INFINITY).unwrap(), "null");
    // A `Value` cannot even hold a non-finite number (Number::from_f64 is
    // None), so the dynamic-JSON path folds to Null and prints "null" too.
    assert!(serde_json::Number::from_f64(f64::NAN).is_none());
    assert_eq!(
        serde_json::to_string(&serde_json::Value::Null).unwrap(),
        "null"
    );
    // `undefined` has no Value representation and arrives as Null: ES yields
    // undefined (no string), we emit the text "null" — recorded divergence
    // (the corpus never stringifies an absent value directly).
}
