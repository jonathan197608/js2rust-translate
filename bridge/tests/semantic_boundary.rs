//! semantic_boundary.rs — S1 value-domain boundary cluster tests.
//!
//! Every runtime anchor in crates/docs/SEMANTIC_ANCHORS.toml (segment A: jsrt +
//! prelude_native) passes through the boundary clusters the v3 plan fixed:
//! NaN/±0/±Infinity, empty/blank strings, Unicode, Latin-1, negative
//! instants, calendar roll-overs. Probing the BOUNDARY is what makes the
//! clause anchor testable — the mid-domain is already exercised by the
//! corpus suites (verify_semantic).
//!
//! Emitted-semantics boundaries (expr.rs `f64::round` half-case etc.) are
//! the S2 matrix's job; here we only pin the callables that exist.

use js2rust_bridge::jsrt::date;
use js2rust_bridge::jsrt::misc;
use js2rust_bridge::jsrt::regex;
use js2rust_bridge::prelude_native as pn;

// ---------------------------------------------------------------------------
// prelude_native — URI / Annex-B codec clusters
// ---------------------------------------------------------------------------

#[test]
fn bnd_uri_unreserved_set_and_utf8_bytes() {
    // ES 19.2.6.4 / legacy 19.5.5.1: unreserved = ALPHA DIGIT - _ . ! ~ * ' ( )
    assert_eq!(pn::encode_uri_component("aZ0-_.!~*'()"), "aZ0-_.!~*'()");
    // The URI reserved set is NOT in the component-unreserved set.
    assert_eq!(
        pn::encode_uri_component("a b&c=d/e?f"),
        "a%20b%26c%3Dd%2Fe%3Ff"
    );
    // `%` itself encodes.
    assert_eq!(pn::encode_uri_component("100%"), "100%25");
    // Empty string is the identity.
    assert_eq!(pn::encode_uri_component(""), "");
    // Whitespace and Unicode go through their UTF-8 byte runs.
    assert_eq!(pn::encode_uri_component("中"), "%E4%B8%AD");
    assert_eq!(pn::encode_uri_component("\t"), "%09");
}

#[test]
fn bnd_uri_decode_both_hex_cases_and_non_utf8() {
    assert_eq!(pn::decode_uri_component("%E4%B8%AD").as_deref(), Ok("中"));
    // Lower-case hex must decode identically.
    assert_eq!(pn::decode_uri_component("%e4%b8%ad").as_deref(), Ok("中"));
    // Truncated run / bare `%` / non-hex digits are URIErrors.
    assert!(pn::decode_uri_component("%E4%B8").is_err());
    assert!(pn::decode_uri_component("100%").is_err());
    assert!(pn::decode_uri_component("%G1").is_err());
    // A VALID percent-run decoding to a non-UTF-8 byte sequence is an error
    // too — JS decodeURIComponent("%FF") throws URIError, same here.
    assert!(pn::decode_uri_component("%FF").is_err());
    // Identity on plain text and empty input.
    assert_eq!(pn::decode_uri_component("").as_deref(), Ok(""));
    assert_eq!(pn::decode_uri_component("plain").as_deref(), Ok("plain"));
    // Round-trip over the CJK + reserved range.
    let s = "订单编码 E100%&?";
    let enc = pn::encode_uri_component(s);
    assert_eq!(pn::decode_uri_component(&enc).as_deref(), Ok(s));
}

#[test]
fn bnd_annexb_escape_latin1_and_bmp() {
    // B.2.1: alphanumerics AND @*_+-./ pass through.
    assert_eq!(pn::escape("aZ0@*_+-./"), "aZ0@*_+-./");
    // Code units <= 0xFF become %XX (Latin-1 code unit, e.g. é = U+00E9).
    assert_eq!(pn::escape("é"), "%E9");
    assert_eq!(pn::escape(" "), "%20");
    assert_eq!(pn::escape("\"'"), "%22%27");
    // BMP above 0xFF becomes %uXXXX (中 = U+4E2D).
    assert_eq!(pn::escape("中"), "%u4E2D");
    // Empty is empty.
    assert_eq!(pn::escape(""), "");
}

#[test]
fn bnd_annexb_unescape_latin1_not_utf8() {
    // B.2.2: %XX is U+00XX, a Latin-1 code unit — NOT a UTF-8 byte.
    assert_eq!(pn::unescape("%E9"), "é");
    assert_eq!(pn::unescape("%20"), " ");
    // %uXXXX form.
    assert_eq!(pn::unescape("%u4E2D"), "中");
    // Mixed run.
    assert_eq!(pn::unescape("a%20b%u4E2Dc"), "a b中c");
    // Truncated/malformed sequences pass through verbatim (JS behaviour).
    assert_eq!(pn::unescape("%u4E2"), "%u4E2");
    assert_eq!(pn::unescape("%G1"), "%G1");
    assert_eq!(pn::unescape("100%"), "100%");
    // The corpus idiom unescape(encodeURIComponent(s)) reads s's UTF-8
    // bytes back ONE CHAR PER BYTE (B.2.2 %XX = Latin-1 code unit) — the
    // module doc's parity anchor. This is NOT identity: it is the
    // byte-per-char reading the corpus relies on in GraphQL escaping.
    // 中 = UTF-8 E4 B8 AD -> Latin-1 chars U+00E4 U+00B8 U+00AD. The soft
    // hyphen stays escaped (\u{ad}) so clippy's invisible_characters is
    // happy — the value is what B.2.2 produces, soft hyphen included.
    assert_eq!(
        pn::unescape(&pn::encode_uri_component("中")),
        "\u{e4}\u{b8}\u{ad}"
    );
    assert_eq!(pn::unescape(&pn::encode_uri_component("ff")), "ff");
}

// ---------------------------------------------------------------------------
// jsrt::date — calendar / negative-instant clusters
// ---------------------------------------------------------------------------

#[test]
fn bnd_date_parse_shapes_and_ignored_suffixes() {
    assert_eq!(date::parse("1970-01-01"), 0);
    assert_eq!(date::parse("1970-01-01T00:00:00"), 0);
    // Space separator accepted.
    assert_eq!(date::parse("1970-01-01 08:00:00"), 8 * date::HOUR_MS);
    // `.mmm` and `Z`/offset suffixes are ignored by design (wall-clock).
    assert_eq!(date::parse("1970-01-01T00:00:00.678"), 0);
    assert_eq!(date::parse("1970-01-01T00:00:00Z"), 0);
    assert_eq!(
        date::parse("2026-06-01T20:00:00.999+08:00"),
        date::parse("2026-06-01 20:00:00")
    );
    // Invalid inputs fold to 0 (the corpus null->0 policy; JS would be NaN).
    assert_eq!(date::parse("bad"), 0);
    assert_eq!(date::parse("1970-1-1"), 0);
    assert_eq!(date::parse(""), 0);
    // Millisecond part never enters: 00:00:00.999 == 00:00:00.000.
    assert_eq!(
        date::parse("2026-01-01 12:00:00.999"),
        date::parse("2026-01-01 12:00:00")
    );
}

#[test]
fn bnd_date_negative_instant_components() {
    // -1 ms is 1969-12-31T23:59:59.999Z — every getter must agree, exactly
    // like the ES getters on a negative instant.
    assert_eq!(date::to_iso(-1), "1969-12-31T23:59:59.999Z");
    assert_eq!(date::year(-1, 0), 1969);
    assert_eq!(date::month(-1, 0), 11);
    assert_eq!(date::day(-1, 0), 31);
    assert_eq!(date::hour(-1, 0), 23);
    assert_eq!(date::minute(-1, 0), 59);
    assert_eq!(date::second(-1, 0), 59);
    assert_eq!(date::milli(-1), 999);
    // getMilliseconds on a negative instant: rem_euclid matches ES (999).
    assert_eq!(date::milli(-1000), 0);
    assert_eq!(date::milli(-1001), 999);
}

#[test]
fn bnd_date_day_zero_rolls_to_previous_month() {
    // `new Date(y, m, 0)` — the corpus idiom for "last day of prev month".
    let t = date::from_ymd(2026, 0, 0, 12, 0, 0, 0);
    let p = date::parts(t, 0);
    assert_eq!((p.year, p.month, p.day), (2025, 11, 31));
    assert_eq!(p.hour, 12);
    // Same via the public setter from a known instant in Jan 2026.
    let jan = date::from_ymd(2026, 0, 15, 0, 0, 0, 0);
    let set0 = date::set_day(jan, 0, 0);
    let p0 = date::parts(set0, 0);
    assert_eq!((p0.year, p0.month, p0.day), (2025, 11, 31));
}

#[test]
fn bnd_date_leap_day_rollover_matches_es_makeday() {
    // 2024 is a leap year: Feb 29 stays Feb 29.
    let t = date::from_ymd(2024, 1, 29, 0, 0, 0, 0);
    let p = date::parts(t, 0);
    assert_eq!((p.year, p.month, p.day), (2024, 1, 29));
    // 2023 is not: Feb 29 rolls to Mar 1 — exactly what ES MakeDay does for
    // new Date(2023, 1, 29).
    let t = date::from_ymd(2023, 1, 29, 0, 0, 0, 0);
    let p = date::parts(t, 0);
    assert_eq!((p.year, p.month, p.day), (2023, 2, 1));
}

#[test]
fn bnd_date_weekday_real_calendar() {
    // Known weekdays (checked against the civil calendar):
    // 1970-01-01 Thu, 2024-01-01 Mon, 2026-01-01 Thu, 2026-11-01 Sun.
    assert_eq!(date::day_of_week(0, 0), 4);
    assert_eq!(date::day_of_week(date::parse("2024-01-01"), 0), 1);
    assert_eq!(date::day_of_week(date::parse("2026-01-01"), 0), 4);
    assert_eq!(date::day_of_week(date::parse("2026-11-01"), 0), 0);
    // 20:00 UTC is already the next day at +08:00 — the tz boundary case
    // from the module doc.
    let t = date::parse("2026-06-01 20:00:00");
    assert_eq!(date::day(t, 0), 1);
    assert_eq!(date::day(t, 8 * 3600), 2);
}

#[test]
fn bnd_date_setters_keep_unnamed_parts() {
    let t = date::from_ymd(2026, 7, 15, 10, 20, 30, 0) + 405; // +405ms
                                                              // setMonth keeps day + time-of-day.
    let m = date::set_month(t, 11, 25, 0);
    let p = date::parts(m, 0);
    assert_eq!((p.year, p.month, p.day), (2026, 11, 25));
    assert_eq!((p.hour, p.minute, p.second), (10, 20, 30));
    assert_eq!(p.milli, 405);
    // setHours replaces the whole time-of-day but keeps the date.
    let h = date::set_hours(t, 1, 2, 3, 4, 0);
    let p = date::parts(h, 0);
    assert_eq!((p.month, p.day), (7, 15));
    assert_eq!((p.hour, p.minute, p.second), (1, 2, 3));
    assert_eq!(p.milli, 4);
    // setFullYear keeps month/day/time.
    let y = date::set_year(t, 1999, 0);
    let p = date::parts(y, 0);
    assert_eq!((p.year, p.month, p.day), (1999, 7, 15));
    assert_eq!((p.hour, p.minute, p.second), (10, 20, 30));
}

#[test]
fn bnd_date_component_dispatch_roundtrip() {
    let t = date::parse("2026-06-01 12:34:56");
    // component_get hits every getter arm with wall-clock UTC.
    assert_eq!(date::component_get(t, "getFullYear"), 2026);
    assert_eq!(date::component_get(t, "getYear"), 2026);
    assert_eq!(date::component_get(t, "getMonth"), 5);
    assert_eq!(date::component_get(t, "getDate"), 1);
    assert_eq!(date::component_get(t, "getHours"), 12);
    assert_eq!(date::component_get(t, "getMinutes"), 34);
    assert_eq!(date::component_get(t, "getSeconds"), 56);
    assert_eq!(date::component_get(t, "getTime"), t);
    // component_set keeps the parts it does not name.
    let s = date::component_set(t, "setHours", 9);
    assert_eq!(date::hour(s, 0), 9);
    assert_eq!(date::minute(s, 0), 34);
}

// ---------------------------------------------------------------------------
// jsrt::misc — random domain + template stringify
// ---------------------------------------------------------------------------

#[test]
fn bnd_random_f64_stays_in_half_open_unit() {
    for _ in 0..10_000 {
        let x = misc::random_f64();
        assert!(
            (0.0..1.0).contains(&x),
            "Math.random contract is [0,1), got {x}"
        );
    }
}

#[test]
fn bnd_gen_verify_code_six_digits() {
    for _ in 0..2_000 {
        let v = misc::gen_verify_code();
        assert!(
            (100_000..1_000_000).contains(&v),
            "six-digit range, got {v}"
        );
    }
}

#[test]
fn bnd_js_template_stringify_escape_table() {
    // String leaves get the QuoteJSONString escape body without quotes.
    let v = serde_json::json!({
        "a": "quote \" backslash \\ nl \n tab \t cr \r bs \u{8} ff \u{c}",
        "arr": ["x\ny", 42, true, null],
        "obj": { "k": "v", "n": 7 },
        "num": 3.5,
        "bool": false
    });
    let out = misc::js_template_stringify(&v);
    assert_eq!(
        out["a"],
        serde_json::json!("quote \\\" backslash \\\\ nl \\n tab \\t cr \\r bs \\b ff \\f")
    );
    // Array/object recurse; non-string leaves verbatim.
    assert_eq!(out["arr"][0], serde_json::json!("x\\ny"));
    assert_eq!(out["arr"][1], serde_json::json!(42));
    assert_eq!(out["arr"][3], serde_json::json!(null));
    assert_eq!(out["obj"]["k"], serde_json::json!("v"));
    assert_eq!(out["num"], serde_json::json!(3.5));
    assert_eq!(out["bool"], serde_json::json!(false));
    // Empty string / top-level scalar stay untouched-by-quotes too.
    assert_eq!(
        misc::js_template_stringify(&serde_json::json!("")),
        serde_json::json!("")
    );
    assert_eq!(
        misc::js_template_stringify(&serde_json::json!(12)),
        serde_json::json!(12)
    );
}

// ---------------------------------------------------------------------------
// jsrt::regex — replacement refs + capture-group-split divergence pin
// ---------------------------------------------------------------------------

#[test]
fn bnd_regex_replace_dollar_refs() {
    // `$1`/`${1}` substitution goes through the rust replacement syntax,
    // which the corpus uses in JS shape too.
    assert_eq!(regex::replace("ab12cd", r"(\d+)", "<$1>"), "ab<12>cd");
    assert_eq!(
        regex::replace("ab12cd34", r"(\d)(\d)", "[$2$1]"),
        "ab[21]cd[43]"
    );
}

#[test]
fn bnd_regex_split_drops_capture_groups_documented_divergence() {
    // ES String.prototype.split with a regex INCLUDES the capture groups in
    // the result; the lowered form returns the segments only. This test
    // documents the divergence as the current contract (SEMANTIC_ANCHORS
    // regex.split note).
    assert_eq!(regex::split("a1b22c", r"(\d+)"), vec!["a", "b", "c"]);
}

#[test]
fn bnd_regex_lazy_vs_greedy() {
    // Lazy vs greedy alternation must not change the FIRST whole match in
    // the capture form.
    let caps = regex::captures("<a><b>", r"<(.*?)>").expect("lazy matches");
    assert_eq!(caps, serde_json::json!(["<a>", "a"]));
    let greedy = regex::captures("<a><b>", r"<(.*)>").expect("greedy matches");
    assert_eq!(greedy, serde_json::json!(["<a><b>", "a><b"]));
}

#[test]
fn bnd_regex_empty_pattern_matches_empty_everywhere() {
    // JS /(?:)/ matches at every position; our test/captures forms only see
    // the first (position 0) — the exec primitive handles the walk.
    assert!(regex::test("abc", ""));
    assert_eq!(regex::captures("abc", ""), Some(serde_json::json!([""])));
}

// ---------------------------------------------------------------------------
// PROBE result promoted to an assertion (read from the implementation,
// 2026-11-01): setMonth(12) lands in Jan of the NEXT year, exactly the ES
// MakeDay behaviour the anchor note claims.
// ---------------------------------------------------------------------------
#[test]
fn bnd_date_setmonth_out_of_range_month_matches_es_makeday() {
    // `setMonth(12)` (0-based month 12 = next January) normalises through the
    // Hinnant core to the following year, matching ES MakeDay for
    // new Date(y, 12, d) -> Jan d of y+1.
    let t = date::from_ymd(2026, 11, 15, 0, 0, 0, 0);
    let m12 = date::set_month(t, 12, 15, 0);
    let p = date::parts(m12, 0);
    assert_eq!((p.year, p.month, p.day), (2027, 0, 15));
}
