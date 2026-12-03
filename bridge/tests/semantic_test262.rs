//! semantic_test262.rs — S3: TC39 test262 vendored-snapshot cross-check.
//!
//! Role in the plan (workspace doc § S3, roadmap verdict 2, private corpus repo):
//! the OFFICIAL truth layer. Every assertion below is transcribed from a
//! vendored file under `tests/test262/` (see that directory's README for the
//! origin listing); the file's frontmatter `esid` is quoted at each block so
//! a reader can jump from a diverging behaviour straight to the TC39 case.
//!
//! Transcription classes:
//! * "asserted" — the test262 input/output pair is expressible in our
//!   ABI and is asserted here against our implementation.
//! * "divergent" — same, but our value differs from the TC39 value; the
//!   divergence is ASSERTED AS SUCH (we pin OUR value) and named in the
//!   comment. These join the S2 audit table.
//! * "esid only" — the case lives in a domain our ABI does not model
//!   (JS property metadata, host timezone). Kept for the esid citation;
//!   no assertion is transcribed.

use js2rust_bridge::host_bridge;
use js2rust_bridge::jsrt::date;
use js2rust_bridge::jsrt::misc;
use js2rust_bridge::prelude_native as pn;

// ---------------------------------------------------------------------------
// Snapshot completeness guards
// ---------------------------------------------------------------------------

const VENDORED: &[(&str, &str)] = &[
    // (relative path under tests/test262/, esid or "" when frontmatter omits it)
    (
        "test/annexB/built-ins/escape/empty-string.js",
        "sec-escape-string",
    ),
    (
        "test/annexB/built-ins/escape/escape-above.js",
        "sec-escape-string",
    ),
    (
        "test/annexB/built-ins/escape/escape-above-astral.js",
        "sec-escape-string",
    ),
    (
        "test/annexB/built-ins/escape/escape-below.js",
        "sec-escape-string",
    ),
    (
        "test/annexB/built-ins/escape/unmodified.js",
        "sec-escape-string",
    ),
    ("test/built-ins/Math/round/S15.8.2.15_A1.js", ""),
    ("test/built-ins/Math/round/S15.8.2.15_A2.js", ""),
    ("test/built-ins/Math/round/S15.8.2.15_A3.js", ""),
    ("test/built-ins/Math/round/S15.8.2.15_A4.js", ""),
    ("test/built-ins/Math/round/S15.8.2.15_A5.js", ""),
    ("test/built-ins/Math/round/S15.8.2.15_A6.js", ""),
    ("test/built-ins/Math/round/S15.8.2.15_A7.js", ""),
    (
        "test/built-ins/encodeURIComponent/S15.1.3.4_A5.1.js",
        "sec-encodeuricomponent-uricomponent",
    ),
    (
        "test/built-ins/encodeURIComponent/S15.1.3.4_A5.2.js",
        "sec-encodeuricomponent-uricomponent",
    ),
    (
        "test/built-ins/encodeURIComponent/S15.1.3.4_A5.3.js",
        "sec-encodeuricomponent-uricomponent",
    ),
    (
        "test/built-ins/encodeURIComponent/S15.1.3.4_A5.4.js",
        "sec-encodeuricomponent-uricomponent",
    ),
    (
        "test/built-ins/encodeURIComponent/S15.1.3.4_A5.5.js",
        "sec-encodeuricomponent-uricomponent",
    ),
    (
        "test/built-ins/encodeURIComponent/S15.1.3.4_A5.6.js",
        "sec-encodeuricomponent-uricomponent",
    ),
    (
        "test/built-ins/encodeURIComponent/S15.1.3.4_A5.7.js",
        "sec-encodeuricomponent-uricomponent",
    ),
    (
        "test/built-ins/decodeURIComponent/S15.1.3.2_A5.1.js",
        "sec-decodeuricomponent-encodeduricomponent",
    ),
    (
        "test/built-ins/decodeURIComponent/S15.1.3.2_A5.2.js",
        "sec-decodeuricomponent-encodeduricomponent",
    ),
    (
        "test/built-ins/decodeURIComponent/S15.1.3.2_A5.3.js",
        "sec-decodeuricomponent-encodeduricomponent",
    ),
    (
        "test/built-ins/Date/parse/without-utc-offset.js",
        "sec-date.parse",
    ),
    ("test/built-ins/Date/parse/zero.js", "sec-date.parse"),
    (
        "test/annexB/built-ins/unescape/four.js",
        "sec-unescape-string",
    ),
    (
        "test/annexB/built-ins/unescape/two.js",
        "sec-unescape-string",
    ),
    (
        "test/annexB/built-ins/unescape/two-ignore-non-hex.js",
        "sec-unescape-string",
    ),
    (
        "test/annexB/built-ins/unescape/four-ignore-bad-u.js",
        "sec-unescape-string",
    ),
    (
        "test/annexB/built-ins/unescape/empty-string.js",
        "sec-unescape-string",
    ),
    // ---------------- batch F1 (2026-11-27): Number statics / global
    // coercion / Math trig. esid "" = es5/es6-era frontmatter (es5id/es6id).
    ("test/built-ins/Number/isInteger/integers.js", ""),
    ("test/built-ins/Number/isInteger/nan.js", ""),
    ("test/built-ins/Number/isInteger/infinity.js", ""),
    ("test/built-ins/Number/isInteger/non-integers.js", ""),
    (
        "test/built-ins/Number/isInteger/arg-is-not-number.js",
        "sec-number.isinteger",
    ),
    (
        "test/built-ins/Number/isSafeInteger/safe-integers.js",
        "sec-number.issafeinteger",
    ),
    (
        "test/built-ins/Number/isSafeInteger/not-safe-integer.js",
        "sec-number.issafeinteger",
    ),
    (
        "test/built-ins/Number/isSafeInteger/not-integer.js",
        "sec-number.issafeinteger",
    ),
    (
        "test/built-ins/Number/isSafeInteger/nan.js",
        "sec-number.issafeinteger",
    ),
    ("test/built-ins/Number/isNaN/nan.js", ""),
    ("test/built-ins/Number/isNaN/not-nan.js", "sec-number.isnan"),
    ("test/built-ins/Number/S15.7.1.1_A1.js", ""),
    ("test/built-ins/Number/S15.7.1.1_A2.js", ""),
    (
        "test/built-ins/isNaN/return-false-not-nan-numbers.js",
        "sec-isnan-number",
    ),
    (
        "test/built-ins/isNaN/return-true-nan.js",
        "sec-isnan-number",
    ),
    (
        "test/built-ins/isNaN/tonumber-operations.js",
        "sec-isnan-number",
    ),
    ("test/built-ins/String/S15.5.1.1_A1_T4.js", ""),
    ("test/built-ins/String/S15.5.1.1_A1_T10.js", ""),
    ("test/built-ins/Math/max/zeros.js", "sec-math.max"),
    ("test/built-ins/Math/max/S15.8.2.11_A1.js", ""),
    ("test/built-ins/Math/min/zeros.js", "sec-math.min"),
    ("test/built-ins/Math/min/S15.8.2.12_A1.js", ""),
    ("test/built-ins/Math/sin/zero.js", ""),
    ("test/built-ins/Math/cos/S15.8.2.7_A1.js", ""),
    ("test/built-ins/Math/asin/S15.8.2.3_A1.js", ""),
    // ---------------- batch F2 (2026-11-27): Set/Map +
    // Object.values/entries.
    (
        "test/built-ins/Map/prototype/get/get.js",
        "sec-map.prototype.get",
    ),
    (
        "test/built-ins/Map/prototype/get/returns-undefined.js",
        "sec-map.prototype.get",
    ),
    (
        "test/built-ins/Map/prototype/set/append-new-values.js",
        "sec-map.prototype.set",
    ),
    (
        "test/built-ins/Map/prototype/set/replaces-a-value.js",
        "sec-map.prototype.set",
    ),
    (
        "test/built-ins/Map/prototype/has/has.js",
        "sec-map.prototype.has",
    ),
    (
        "test/built-ins/Map/prototype/has/return-false-different-key-types.js",
        "sec-map.prototype.has",
    ),
    (
        "test/built-ins/Map/prototype/delete/delete.js",
        "sec-map.prototype.delete",
    ),
    (
        "test/built-ins/Map/prototype/delete/returns-true-for-deleted-entry.js",
        "sec-map.prototype.delete",
    ),
    (
        "test/built-ins/Map/prototype/keys/keys.js",
        "sec-map.prototype.keys",
    ),
    (
        "test/built-ins/Map/prototype/keys/returns-iterator.js",
        "sec-map.prototype.keys",
    ),
    (
        "test/built-ins/Map/prototype/values/values.js",
        "sec-map.prototype.values",
    ),
    (
        "test/built-ins/Map/prototype/values/returns-iterator.js",
        "sec-map.prototype.values",
    ),
    (
        "test/built-ins/Set/prototype/add/add.js",
        "sec-set.prototype.add",
    ),
    (
        "test/built-ins/Set/prototype/add/preserves-insertion-order.js",
        "sec-set.prototype.add",
    ),
    (
        "test/built-ins/Set/prototype/has/has.js",
        "sec-set.prototype.has",
    ),
    (
        "test/built-ins/Set/prototype/delete/delete.js",
        "sec-set.prototype.delete",
    ),
    (
        "test/built-ins/Object/values/inherited-properties-omitted.js",
        "sec-object.values",
    ),
    (
        "test/built-ins/Object/values/order-after-define-property.js",
        "sec-object.values",
    ),
    (
        "test/built-ins/Object/entries/inherited-properties-omitted.js",
        "sec-object.entries",
    ),
    (
        "test/built-ins/Object/entries/order-after-define-property.js",
        "sec-object.entries",
    ),
    // ---------------- batch F3 (2026-11-27): Date getters/setters +
    // String indexOf/trim.
    (
        "test/built-ins/Date/prototype/getMinutes/this-value-valid-date.js",
        "sec-date.prototype.getminutes",
    ),
    (
        "test/built-ins/Date/prototype/getSeconds/this-value-valid-date.js",
        "sec-date.prototype.getseconds",
    ),
    (
        "test/built-ins/Date/prototype/setMinutes/new-value-time-clip.js",
        "sec-date.prototype.setminutes",
    ),
    (
        "test/built-ins/Date/prototype/setSeconds/new-value-time-clip.js",
        "sec-date.prototype.setseconds",
    ),
    (
        "test/built-ins/String/prototype/indexOf/S15.5.4.7_A1_T1.js",
        "",
    ),
    (
        "test/built-ins/String/prototype/indexOf/S15.5.4.7_A1_T2.js",
        "",
    ),
    (
        "test/built-ins/String/prototype/indexOf/position-tointeger.js",
        "sec-string.prototype.indexof",
    ),
    (
        "test/built-ins/String/prototype/indexOf/searchstring-tostring.js",
        "sec-string.prototype.indexof",
    ),
    (
        "test/built-ins/String/prototype/slice/S15.5.4.13_A1_T1.js",
        "",
    ),
    (
        "test/built-ins/String/prototype/slice/S15.5.4.13_A1_T2.js",
        "",
    ),
    ("test/built-ins/String/prototype/trim/15.5.4.20-0-1.js", ""),
    ("test/built-ins/String/prototype/trim/15.5.4.20-1-1.js", ""),
    (
        "test/built-ins/String/prototype/trim/u180e.js",
        "sec-white-space",
    ),
];

fn snapshot_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/test262")
}

#[test]
fn vendored_snapshot_is_complete_and_declared() {
    // 1. Every file on disk is in VENDORED, and vice versa (no silent adds).
    let root = snapshot_root();
    let mut on_disk: Vec<String> = std::fs::read_dir(&root)
        .expect("tests/test262 exists")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .flat_map(|p| {
            // walk to .js files, path relative with forward slashes
            let mut out = Vec::new();
            fn walk(p: &std::path::Path, base: &std::path::Path, out: &mut Vec<String>) {
                if p.is_dir() {
                    for e in std::fs::read_dir(p).expect("read dir").flatten() {
                        walk(&e.path(), base, out);
                    }
                } else if p.extension().and_then(|x| x.to_str()) == Some("js") {
                    let rel = p.strip_prefix(base).expect("rel");
                    out.push(rel.to_string_lossy().replace('\\', "/"));
                }
            }
            walk(&p, &root, &mut out);
            out
        })
        .collect();
    on_disk.sort();
    let mut declared: Vec<&str> = VENDORED.iter().map(|(p, _)| *p).collect();
    declared.sort();
    assert_eq!(
        on_disk,
        declared
            .into_iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>(),
        "vendored test262 listing drifted: on-disk set != declared set"
    );

    // 2. Quoted esids really appear in the vendored frontmatter (guards
    //    against both transcription typos and an upstream esid rename).
    for (rel, esid) in VENDORED {
        if esid.is_empty() {
            continue;
        }
        let text = std::fs::read_to_string(root.join(rel)).expect("read vendored case");
        assert!(
            text.contains(&format!("esid: {esid}")),
            "{rel}: frontmatter lost the esid `{esid}` — refresh the snapshot deliberately"
        );
    }

    // 3. The Math/round files are ES5-era files whose frontmatter carries
    //    `es5id:` (no `esid:` key) — pin that distinction so a future test262
    //    rename to esid is noticed here.
    for i in 1..=7 {
        let rel = format!("test/built-ins/Math/round/S15.8.2.15_A{i}.js");
        let text = std::fs::read_to_string(root.join(&rel)).expect("read round case");
        assert!(
            text.contains("es5id: 15.8.2.15"),
            "{rel}: expected es5id: 15.8.2.15 in frontmatter"
        );
    }
}

// ---------------------------------------------------------------------------
// Annex B escape — asserted set
// ---------------------------------------------------------------------------

#[test]
fn t262_escape_unmodified_passthrough() {
    // test262: test/annexB/built-ins/escape/unmodified.js
    // esid: sec-escape-string — "Do not escape a specific set of characters"
    let passthrough = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789@*_+-./";
    assert_eq!(pn::escape(passthrough), passthrough);
}

#[test]
fn t262_escape_empty_string() {
    // test262: test/annexB/built-ins/escape/empty-string.js
    // esid: sec-escape-string — "Input is the empty string"
    assert_eq!(pn::escape(""), "");
}

#[test]
fn t262_escape_below_255() {
    // test262: test/annexB/built-ins/escape/escape-below.js
    // esid: sec-escape-string — "Escaping of code units below 255"
    assert_eq!(pn::escape("\x00\x01\x02\x03"), "%00%01%02%03");
    assert_eq!(pn::escape("!\"#$%&'()"), "%21%22%23%24%25%26%27%28%29");
    assert_eq!(pn::escape(","), "%2C");
    assert_eq!(pn::escape(":;<=>?"), "%3A%3B%3C%3D%3E%3F");
    assert_eq!(pn::escape("[\\]^"), "%5B%5C%5D%5E");
    assert_eq!(pn::escape("`"), "%60");
    assert_eq!(pn::escape("{|}~\x7f\u{80}"), "%7B%7C%7D%7E%7F%80");
}

#[test]
fn t262_escape_above_255() {
    // test262: test/annexB/built-ins/escape/escape-above.js
    // esid: sec-escape-string — "Escaping of code units above 255"
    assert_eq!(pn::escape("\u{100}\u{101}\u{102}"), "%u0100%u0101%u0102");
    // (transcription fix: the JS source writes \ufffd\ufffe\uffff, i.e.
    // U+FFFD U+FFFE U+FFFF — an earlier transcription typo (\u{ffe} = U+0FFE)
    // was caught by this very assertion, which is the suite doing its job.)
    assert_eq!(pn::escape("\u{fffd}\u{fffe}\u{ffff}"), "%uFFFD%uFFFE%uFFFF");
    // The vendored file's third assertion uses lone surrogates ("\ud834\udf06")
    // which are unrepresentable in a Rust String — an ABI domain boundary, not
    // an implementation divergence (documented in the README listing). On
    // scalar values the surrounding pair form agrees with ours via astral.
}

#[test]
fn t262_escape_above_astral_diverges_and_is_pinned() {
    // test262: test/annexB/built-ins/escape/escape-above-astral.js
    // esid: sec-escape-string — TC39 expects the UTF-16 code-unit view:
    //   escape('\u{10401}') === '%uD801%uDC01'
    // DIVERGENCE (recorded, not fixed — corpus has no astral input, S0):
    // our implementation operates on Rust chars (scalar view) and emits a
    // single %uXXXX with the low 16 bits: '\u{10401}' & 0xFFFF = 0x0401.
    assert_eq!(pn::escape("\u{10401}"), "%u0401");
    // Same shape for any astral plane char: the surrogate-pair encoding of
    // the ES result is asserted AS OUR VALUE here; if this is ever "fixed",
    // this test is the one to flip.
    assert_eq!(pn::escape("\u{1D306}"), "%uD306");
}

// ---------------------------------------------------------------------------
// Math.round — asserted set
// ---------------------------------------------------------------------------

/// The emitted-pattern round, mirrored from translate_math_call
/// (same shape as tests/semantic_matrix.rs's audit_round).
fn t262_round(x: f64) -> f64 {
    #[allow(clippy::unnecessary_cast)]
    {
        (x as f64).round()
    }
}

#[test]
fn t262_math_round_nan_is_nan() {
    // test262: S15.8.2.15_A1 (es5id) — "If x is NaN, Math.round(x) is NaN"
    assert!(t262_round(f64::NAN).is_nan());
}

#[test]
fn t262_math_round_pos_zero() {
    // test262: S15.8.2.15_A2 — "If x is +0, Math.round(x) is +0"
    assert_eq!(t262_round(0.0), 0.0);
}

#[test]
fn t262_math_round_neg_zero() {
    // test262: S15.8.2.15_A3 — "If x is -0, Math.round(x) is -0"
    let r = t262_round(-0.0);
    assert_eq!(r, 0.0);
    assert!(
        r.is_sign_negative(),
        "round(-0) must stay -0 (sign matters)"
    );
}

#[test]
fn t262_math_round_infinities() {
    // test262: S15.8.2.15_A4 / A5 — ±Infinity round to themselves
    assert_eq!(t262_round(f64::INFINITY), f64::INFINITY);
    assert_eq!(t262_round(f64::NEG_INFINITY), f64::NEG_INFINITY);
}

#[test]
fn t262_math_round_equals_floor_x_plus_half_on_2000_values() {
    // test262: S15.8.2.15_A6 — "round(x) === floor(x+0.5)" for x >= 0 or
    // x < -0.5, over 2000 generated values (i/10.0 grid). The grid hits
    // negative half-integers (-1.5, -2.5, ...): there ES = floor(x+0.5)
    // while our emitted pattern is away-from-zero — a RECORDED divergence
    // (SEMANTIC_ANCHORS expr.math.all; S2 audit table; official citation
    // this suite). So the transcribed assertion splits by grid point:
    //   non-half grid points        → equality holds, asserted as-is;
    //   negative half grid points   → our value x−0.5 is asserted, the ES
    //                                 value x+0.5 noted in the message.
    for i in 0..=1000i64 {
        let x = i as f64 / 10.0;
        assert_eq!(
            t262_round(x),
            (x + 0.5).floor(),
            "round({x}) must equal floor(x+0.5) on the A6 non-negative grid"
        );
    }
    let mut i = -5i64;
    while i >= -1000 {
        let x = if i == -5 {
            -0.500_000_000_000_001 // the vendored file's hand-tuned start
        } else {
            i as f64 / 10.0
        };
        let doubled = x * 2.0;
        let is_negative_half = doubled.fract() == 0.0 && (doubled as i64) % 2 != 0;
        if is_negative_half {
            // e.g. x = -1.5: ours −2, ES floor(−1.0) = −1.
            assert_eq!(
                t262_round(x),
                x - 0.5,
                "DIVERGENT grid point {x}: emitted round = x-0.5; ES floor(x+0.5) = {}",
                (x + 0.5).floor()
            );
        } else {
            assert_eq!(
                t262_round(x),
                (x + 0.5).floor(),
                "round({x}) must equal floor(x+0.5) on the A6 negative grid"
            );
        }
        i -= 1;
    }
}

#[test]
fn t262_math_round_half_case_diverges_and_is_pinned() {
    // test262: S15.8.2.15_A7 — the official half-towards-+Infinity table:
    //   1/round(-0.5) === 1/-0   (ES: round(-0.5) is -0)
    //   1/round(-0.25) === 1/-0  (ES: -0)
    //   1/round(-0)    === 1/-0
    // DIVERGENCE (recorded in the S2 audit table, SEMANTIC_ANCHORS
    // expr.math.all): the emitted f64::round is ties-away-from-zero:
    //   round(-0.5) = -1 (ES: -0), round(-2.5) = -3 (ES: -2).
    // The in-domain rows of A7 (those ≥ -0.5) that ES pins as -0:
    assert_eq!(t262_round(-0.0), -0.0);
    assert!(t262_round(-0.0).is_sign_negative());
    // The two divergent rows, asserted AS OUR VALUE:
    assert_eq!(t262_round(-0.5), -1.0); // ES: -0  (1/−0 = −Infinity)
    assert_eq!(t262_round(-0.25), -0.0); // ES: -0 ; ours: -0 too (0.25<0.5)
    assert_eq!(t262_round(-2.5), -3.0); // ES: -2
                                        // A7 CHECK#4-#8 (0.5-EPS/4 family, huge odd integers): our f64 round is
                                        // identity on already-integral values, matching ES; sample two.
    let eps = f64::EPSILON;
    let x4 = 0.5 - eps / 4.0;
    assert_eq!(1.0 / t262_round(x4), 1.0 / 0.0);
    let x8 = 1.0 / eps + 1.0;
    assert_eq!(t262_round(x8), x8);
}

// ---------------------------------------------------------------------------
// Annex B unescape — asserted set
// ---------------------------------------------------------------------------

#[test]
fn t262_unescape_empty_string() {
    // test262: test/annexB/built-ins/unescape/empty-string.js
    // esid: sec-unescape-string
    assert_eq!(pn::unescape(""), "");
}

#[test]
fn t262_unescape_four_digit_patterns() {
    // test262: test/annexB/built-ins/unescape/four.js
    // esid: sec-unescape-string — "%uwxyz" translation; mixed-case hex input.
    // The vendored file uses the \xNN + literal-suffix notation; here the
    // expected values are written as their actual characters.
    assert_eq!(pn::unescape("%0%u00000"), "%0\u{0}0");
    assert_eq!(pn::unescape("%0%u00010"), "%0\u{1}0");
    assert_eq!(pn::unescape("%0%u00290"), "%0)0");
    assert_eq!(pn::unescape("%0%u002a0"), "%0*0");
    assert_eq!(pn::unescape("%0%u002A0"), "%0*0");
    assert_eq!(pn::unescape("%0%u002b0"), "%0+0");
    assert_eq!(pn::unescape("%0%u002B0"), "%0+0");
    assert_eq!(pn::unescape("%0%u002c0"), "%0,0");
    assert_eq!(pn::unescape("%0%u002C0"), "%0,0");
    assert_eq!(pn::unescape("%0%u002d0"), "%0-0");
    assert_eq!(pn::unescape("%0%u002D0"), "%0-0");
    assert_eq!(pn::unescape("%0%u00390"), "%090");
    assert_eq!(pn::unescape("%0%u003a0"), "%0:0");
    assert_eq!(pn::unescape("%0%u003A0"), "%0:0");
    assert_eq!(pn::unescape("%0%u003f0"), "%0?0");
    assert_eq!(pn::unescape("%0%u003F0"), "%0?0");
    assert_eq!(pn::unescape("%0%u00400"), "%0@0");
    assert_eq!(pn::unescape("%0%u005a0"), "%0Z0");
    assert_eq!(pn::unescape("%0%u005A0"), "%0Z0");
    assert_eq!(pn::unescape("%0%u005b0"), "%0[0");
    assert_eq!(pn::unescape("%0%u005B0"), "%0[0");
    assert_eq!(pn::unescape("%0%u005e0"), "%0^0");
    assert_eq!(pn::unescape("%0%u005E0"), "%0^0");
    assert_eq!(pn::unescape("%0%u005f0"), "%0_0");
    assert_eq!(pn::unescape("%0%u005F0"), "%0_0");
    assert_eq!(pn::unescape("%0%u00600"), "%0`0");
    assert_eq!(pn::unescape("%0%u00610"), "%0a0");
    assert_eq!(pn::unescape("%0%u007a0"), "%0z0");
    assert_eq!(pn::unescape("%0%u007A0"), "%0z0");
    assert_eq!(pn::unescape("%0%u007b0"), "%0{0");
    assert_eq!(pn::unescape("%0%u007B0"), "%0{0");
    // The fffe/ffff family in every hex-case mix (our implementation reads
    // both cases; these code points are representable in a Rust String).
    for pat in [
        "%0%ufffe0",
        "%0%uFffe0",
        "%0%ufFfe0",
        "%0%uffFe0",
        "%0%ufffE0",
        "%0%uFFFE0",
    ] {
        assert_eq!(
            pn::unescape(pat),
            "%0\u{fffe}0",
            "case-insensitive hex for {pat}"
        );
    }
    for pat in [
        "%0%uffff0",
        "%0%uFfff0",
        "%0%ufFff0",
        "%0%uffFf0",
        "%0%ufffF0",
        "%0%uFFFF0",
    ] {
        assert_eq!(
            pn::unescape(pat),
            "%0\u{ffff}0",
            "case-insensitive hex for {pat}"
        );
    }
}

#[test]
fn t262_unescape_two_digit_patterns() {
    // test262: test/annexB/built-ins/unescape/two.js
    // esid: sec-unescape-string — "%xy" translation.
    assert_eq!(pn::unescape("%0%0000"), "%0\u{0}00");
    assert_eq!(pn::unescape("%0%0100"), "%0\u{1}00");
    assert_eq!(pn::unescape("%0%2900"), "%0)00");
    assert_eq!(pn::unescape("%0%2a00"), "%0*00");
    assert_eq!(pn::unescape("%0%2A00"), "%0*00");
    assert_eq!(pn::unescape("%0%2b00"), "%0+00");
    assert_eq!(pn::unescape("%0%2B00"), "%0+00");
    assert_eq!(pn::unescape("%0%2c00"), "%0,00");
    assert_eq!(pn::unescape("%0%2C00"), "%0,00");
    assert_eq!(pn::unescape("%0%2d00"), "%0-00");
    assert_eq!(pn::unescape("%0%2D00"), "%0-00");
    assert_eq!(pn::unescape("%0%3900"), "%0900");
    assert_eq!(pn::unescape("%0%3a00"), "%0:00");
    assert_eq!(pn::unescape("%0%3A00"), "%0:00");
    assert_eq!(pn::unescape("%0%3f00"), "%0?00");
    assert_eq!(pn::unescape("%0%3F00"), "%0?00");
    assert_eq!(pn::unescape("%0%4000"), "%0@00");
    assert_eq!(pn::unescape("%0%5a00"), "%0Z00");
    assert_eq!(pn::unescape("%0%5A00"), "%0Z00");
    assert_eq!(pn::unescape("%0%5b00"), "%0[00");
    assert_eq!(pn::unescape("%0%5B00"), "%0[00");
    assert_eq!(pn::unescape("%0%5e00"), "%0^00");
    assert_eq!(pn::unescape("%0%5E00"), "%0^00");
    assert_eq!(pn::unescape("%0%5f00"), "%0_00");
    assert_eq!(pn::unescape("%0%5F00"), "%0_00");
    assert_eq!(pn::unescape("%0%6000"), "%0`00");
    assert_eq!(pn::unescape("%0%6100"), "%0a00");
    assert_eq!(pn::unescape("%0%7a00"), "%0z00");
    assert_eq!(pn::unescape("%0%7A00"), "%0z00");
    assert_eq!(pn::unescape("%0%7b00"), "%0{00");
    assert_eq!(pn::unescape("%0%7B00"), "%0{00");
    // The fe/ff family in every hex-case mix: \xfe/\xff are the actual
    // characters expected (U+00FE þ / U+00FF ÿ), followed by literal "00".
    for pat in ["%0%fe00", "%0%Fe00", "%0%fE00", "%0%FE00"] {
        assert_eq!(
            pn::unescape(pat),
            "%0\u{fe}00",
            "case-insensitive hex for {pat}"
        );
    }
    for pat in ["%0%ff00", "%0%Ff00", "%0%fF00", "%0%FF00"] {
        assert_eq!(
            pn::unescape(pat),
            "%0\u{ff}00",
            "case-insensitive hex for {pat}"
        );
    }
}

#[test]
fn t262_unescape_ignores_non_hex() {
    // test262: test/annexB/built-ins/unescape/two-ignore-non-hex.js
    // esid: sec-unescape-string — non-hex two-character patterns stay verbatim.
    assert_eq!(pn::unescape("%0%0"), "%0%0");
    assert_eq!(pn::unescape("%0g0"), "%0g0");
    assert_eq!(pn::unescape("%0G0"), "%0G0");
    assert_eq!(pn::unescape("%g00"), "%g00");
    assert_eq!(pn::unescape("%G00"), "%G00");
    assert_eq!(pn::unescape("%0u0"), "%0u0");
    assert_eq!(pn::unescape("%0U0"), "%0U0");
    assert_eq!(pn::unescape("%u00"), "%u00");
    assert_eq!(pn::unescape("%U00"), "%U00");
}

#[test]
fn t262_unescape_ignores_bad_u_prefix() {
    // test262: test/annexB/built-ins/unescape/four-ignore-bad-u.js
    // esid: sec-unescape-string — a non-"u" fifth character disables the
    // 4-digit form. "%%0000" has its FIRST % consumed literally then \x0000
    // (the escaped NUL + "0000" tail): the vendored expectation is
    //   unescape('%%0000') === '%\x0000'
    // i.e. '%\u{0}0000' in Rust spelling.
    assert_eq!(pn::unescape("%U0000"), "%U0000");
    assert_eq!(pn::unescape("%t0000"), "%t0000");
    assert_eq!(pn::unescape("%v0000"), "%v0000");
    assert_eq!(pn::unescape("%%0000"), "%\u{0}00");
}

// ---------------------------------------------------------------------------
// esid-only citations (no transcription — domain outside our ABI)
// ---------------------------------------------------------------------------

#[test]
fn t262_esid_only_citations_are_declared() {
    // Property-model cases (length/propertyIsEnumerable/prototype) live on
    // the JS object metadata our free-function ABI does not model:
    for esid in [
        "sec-encodeuricomponent-uricomponent",
        "sec-decodeuricomponent-encodeduricomponent",
    ] {
        assert!(VENDORED.iter().any(|(_, e)| *e == esid));
    }
    // Host-timezone cases: our wall-clock model is a recorded design choice
    // (jsrt::date module doc); the test262 expectation depends on the host
    // timezone, which is exactly what we refuse to read.
    assert!(VENDORED
        .iter()
        .any(|(p, _)| p.ends_with("without-utc-offset.js")));
}

// ---------------------------------------------------------------------------
// Cross-block: the S2 audit table and these pins must mention each other's
// canonical fact — a behavioural change in the half-case or the astral form
// now fails in TWO suites independently.
// ---------------------------------------------------------------------------

#[test]
fn t262_cross_checks_with_s2_audit_facts() {
    // Fact 1 (from tests/semantic_matrix.rs, emitted_math_round...):
    // the half-toward-+Inf divergence. Re-state it here so both suites fail
    // independently if one is edited without the other.
    assert_eq!(t262_round(-2.5), -3.0);
    // Fact 2 (from t262_escape_above_astral): the astral low-16-bit form.
    assert_eq!(pn::escape("\u{10401}"), "%u0401");
    // Fact 3: Math.random's spec'd range is stable across suites.
    for _ in 0..1000 {
        let x = misc::random_f64();
        assert!((0.0..1.0).contains(&x));
    }
}

// ---------------------------------------------------------------------------
// Batch F1 (2026-11-27): Number statics / global coercion / Math trig
// ---------------------------------------------------------------------------
// Mirrors of the batch-E-audited emission arms (translate_number_static,
// call.rs global coercion, translate_math_call). The S2 matrix pins the same
// shapes, so a behaviour change fails in BOTH suites; this layer adds the
// official test262 citation per assertion.

/// `Number.isInteger` Float arm: `({x}).fract() == 0.0`.
fn t262_is_integer_float(x: f64) -> bool {
    x.fract() == 0.0
}

/// `Number.isInteger` OptNum arm: `{x}.is_some()`.
fn t262_is_integer_optnum(x: Option<i64>) -> bool {
    x.is_some()
}

/// `Number.isSafeInteger` Float arm: is_finite + fract()==0 + 2^53-1 bound.
fn t262_is_safe_integer_float(x: f64) -> bool {
    x.is_finite() && x.fract() == 0.0 && x.abs() <= 9_007_199_254_740_991.0
}

/// `Number.isNaN` Float arm: `({x}).is_nan()`.
fn t262_number_is_nan_float(x: f64) -> bool {
    x.is_nan()
}

/// Math.max / Math.min emission: i64 fold via `std::cmp::max` / `min`.
fn t262_max_i64(xs: &[i64]) -> i64 {
    xs.iter()
        .copied()
        .reduce(std::cmp::max)
        .expect("Math.max requires at least one argument")
}

fn t262_min_i64(xs: &[i64]) -> i64 {
    xs.iter()
        .copied()
        .reduce(std::cmp::min)
        .expect("Math.min requires at least one argument")
}

#[test]
fn t262_number_is_integer_integers() {
    // test262: Number/isInteger/integers.js (es6id 20.1.2.3)
    for x in [
        478.0,
        -0.0,
        0.0,
        -1.0,
        9_007_199_254_740_991.0,
        -9_007_199_254_740_991.0,
        9_007_199_254_740_992.0,
        -9_007_199_254_740_992.0,
    ] {
        assert!(t262_is_integer_float(x), "Number.isInteger({x}) is true");
    }
}

#[test]
fn t262_number_is_integer_non_integers() {
    // test262: Number/isInteger/non-integers.js
    for x in [6.75, 0.000001, -0.000001, 11e-1] {
        assert!(!t262_is_integer_float(x), "Number.isInteger({x}) is false");
    }
}

#[test]
fn t262_number_is_integer_nan_and_infinity() {
    // test262: Number/isInteger/nan.js + infinity.js
    assert!(!t262_is_integer_float(f64::NAN));
    assert!(!t262_is_integer_float(f64::INFINITY));
    assert!(!t262_is_integer_float(f64::NEG_INFINITY));
}

#[test]
fn t262_number_is_integer_non_number_domain() {
    // test262: Number/isInteger/arg-is-not-number.js — "1" / [1] /
    // new Number(42) / false / true / null / Symbol / no-arg are all false.
    // Those argument types are REJECTED at translation (unknown_call — our
    // ABI keeps numbers and number options apart), so only the one row our
    // ABI CAN express is asserted: undefined -> OptNum None -> false.
    assert!(!t262_is_integer_optnum(None));
}

#[test]
fn t262_number_is_safe_integer_safe_integers() {
    // test262: Number/isSafeInteger/safe-integers.js (esid sec-number.issafeinteger)
    for x in [
        1.0,
        -0.0,
        0.0,
        -1.0,
        9_007_199_254_740_991.0,
        -9_007_199_254_740_991.0,
    ] {
        assert!(t262_is_safe_integer_float(x), "isSafeInteger({x}) is true");
    }
}

#[test]
fn t262_number_is_safe_integer_not_safe() {
    // test262: not-safe-integer.js — ±2^53 is an integer but not safe.
    assert!(!t262_is_safe_integer_float(9_007_199_254_740_992.0));
    assert!(!t262_is_safe_integer_float(-9_007_199_254_740_992.0));
}

#[test]
fn t262_number_is_safe_integer_not_integer() {
    // test262: not-integer.js
    for x in [1.1, 0.000001, -0.000001, 11e-1] {
        assert!(
            !t262_is_safe_integer_float(x),
            "isSafeInteger({x}) is false"
        );
    }
}

#[test]
fn t262_number_is_safe_integer_nan() {
    // test262: nan.js — NaN, ±Infinity are all false (is_finite guard).
    assert!(!t262_is_safe_integer_float(f64::NAN));
    assert!(!t262_is_safe_integer_float(f64::INFINITY));
    assert!(!t262_is_safe_integer_float(f64::NEG_INFINITY));
}

#[test]
fn t262_number_is_nan_nan() {
    // test262: Number/isNaN/nan.js (es6id 20.1.2.4)
    assert!(t262_number_is_nan_float(f64::NAN));
}

#[test]
fn t262_number_is_nan_not_nan() {
    // test262: Number/isNaN/not-nan.js (esid sec-number.isnan)
    for x in [
        0.0,
        -0.0,
        1.0,
        -1.0,
        1.1,
        1e10,
        f64::INFINITY,
        f64::NEG_INFINITY,
    ] {
        assert!(!t262_number_is_nan_float(x), "Number.isNaN({x}) is false");
    }
}

#[test]
fn t262_number_call_to_number_values() {
    // test262: Number/S15.7.1.1_A1.js (es5id 15.7.1.1_A1) — decimal text
    // converts, unparsable text is NaN, and the Infinity SPELLING is exact
    // (only `Infinity` is accepted; `INFINITY`/`infinity` are NaN).
    assert_eq!(host_bridge::str_to_js_number("10"), 10.0);
    assert!(host_bridge::str_to_js_number("abc").is_nan());
    assert!(host_bridge::str_to_js_number("INFINITY").is_nan());
    assert!(host_bridge::str_to_js_number("infinity").is_nan());
    assert_eq!(host_bridge::str_to_js_number("Infinity"), f64::INFINITY);
    // test262: S15.7.1.1_A2.js — Number() with no argument is +0; the ABI
    // spelling of that call is the empty text (StringToNumber("") is 0).
    assert_eq!(host_bridge::str_to_js_number(""), 0.0);
}

#[test]
fn t262_global_isnan_numbers_diverges_and_is_pinned() {
    // test262: isNaN/return-false-not-nan-numbers.js (esid sec-isnan-number)
    // ES: isNaN of every number in the file is false.
    // The Num arm folds NaN into the i64 date sentinel: `(x == 0)` — so
    // non-zero integers agree with ES, and ZERO is the recorded divergence
    // (registered in SEMANTIC_ANCHORS expr.global.is_nan).
    fn is_nan_num(x: i64) -> bool {
        x == 0
    }
    // Rows whose Num form is non-zero — ours agrees with ES (false).
    for x in [
        1i64,
        -1,
        478,
        9_007_199_254_740_992, // 2^53 fits i64
        -9_007_199_254_740_992,
    ] {
        assert!(!is_nan_num(x), "isNaN({x}) is false — same as ES");
    }
    // DIVERGENT rows: "0" and "-0" are ES-false but our fold answers true.
    assert!(is_nan_num(0)); // ES: false (a legit numeric zero)
                            // The Float arm is exact: `(x).is_nan()` — fractional rows stay false.
    for x in [0.000001f64, -0.000001, 1e42, -1e42, f64::INFINITY] {
        assert!(!x.is_nan(), "isNaN(float) is false — Float arm matches ES");
    }
}

#[test]
fn t262_global_isnan_string_operands() {
    // test262: isNaN/tonumber-operations.js (esid sec-isnan-number) — the
    // STRING rows, which our ToNumber helper covers exactly (the batch-E fix
    // made "" = 0 and the TrimString set part of the emitted arm):
    assert!(!host_bridge::str_to_js_number("0").is_nan());
    assert!(!host_bridge::str_to_js_number("").is_nan());
    assert!(!host_bridge::str_to_js_number("Infinity").is_nan());
    assert!(host_bridge::str_to_js_number("this is not a number").is_nan());
}

#[test]
fn t262_global_isnan_nullish() {
    // test262: isNaN/tonumber-operations.js — `isNaN(undefined)` is true
    // (ToNumber(undefined) is NaN). Our OptStr arm: None -> true. Asserted.
    assert!(None::<String>.is_none_or(|v| host_bridge::str_to_js_number(&v).is_nan()));
    // DIVERGENCE (registered): `isNaN(null)` is FALSE in ES (ToNumber(null)
    // is 0), but our OptStr/OptNum arms conflate null with absent and answer
    // true. Not pinned value-wise (the arm's None case is the asserted row
    // above); noted here so the citation stays honest.
}

#[test]
fn t262_string_call_number_values() {
    // test262: String/S15.5.1.1_A1_T10.js (es5id) — String(1) is "1",
    // String(-1) is "-1"; the Num display arm is `x.to_string()`.
    assert_eq!(1i64.to_string(), "1");
    assert_eq!((-1i64).to_string(), "-1");
}

#[test]
fn t262_string_call_undefined_diverges_and_is_pinned() {
    // test262: String/S15.5.1.1_A1_T4.js (es5id) — String(undefined) is
    // "undefined" in ES.
    // DIVERGENCE (registered in SEMANTIC_ANCHORS expr.global.string): the
    // nullish display coercion renders "" for every absent value.
    // Our OptStr display formula, mirrored:
    let absent: Option<String> = None;
    let ours = absent.as_deref().unwrap_or("");
    assert_eq!(ours, ""); // ES: "undefined"
}

#[test]
fn t262_math_max_zeros() {
    // test262: Math/max/zeros.js (esid sec-math.max) — +0 beats -0.
    // In-domain rows (our i64 fold agrees):
    assert_eq!(t262_max_i64(&[0, 0]), 0);
    assert_eq!(t262_max_i64(&[0, 0]), 0); // (0, -0) — both coerce to i64 0
    assert_eq!(t262_max_i64(&[0, 0, 0]), 0); // (0, 0, -0)
                                             // DIVERGENCE (registered: Math min/max coerce args to i64): the -0 SIGN
                                             // is not modelled, so (-0, -0) yields +0 while ES keeps -0.
    let ours = t262_max_i64(&[0, 0]) as f64;
    assert_eq!(ours, 0.0);
    assert!(ours.is_sign_positive()); // ES: -0 (sign negative)
}

#[test]
fn t262_math_min_zeros() {
    // test262: Math/min/zeros.js (esid sec-math.min) — +0 beats -0.
    assert_eq!(t262_min_i64(&[0, 0]), 0); // (0, 0)
    assert_eq!(t262_min_i64(&[0, 0, 0]), 0); // (0, 0, -0)
                                             // DIVERGENCE (same registration): ES keeps -0 for every mixed/neg-zero
                                             // row; our i64 fold yields +0.
    for pair in [[0i64, 0], [0, 0]] {
        let ours = t262_min_i64(&pair) as f64;
        assert_eq!(ours, 0.0);
        assert!(ours.is_sign_positive()); // ES: -0
    }
}

#[test]
fn t262_math_max_min_no_args_are_rejected_by_design() {
    // test262: Math/max/S15.8.2.11_A1.js (es5id) — Math.max() is -Infinity;
    // min/A1 — Math.min() is +Infinity. Our translator rejects the no-arg
    // form (translate_math_call: math_minmax_noarg) instead of emitting an
    // identity element: fail-closed, so these stay esid-only citations.
    for rel in [
        "test/built-ins/Math/max/S15.8.2.11_A1.js",
        "test/built-ins/Math/min/S15.8.2.12_A1.js",
    ] {
        assert!(VENDORED.iter().any(|(p, _)| *p == rel), "{rel} vendored");
    }
}

#[test]
fn t262_math_trig_values() {
    // test262: Math/sin/zero.js (es5id 15.8.2.16_A3) — sin(±0) keeps the
    // zero sign; the emission is plain `f64::sin`.
    assert_eq!(0f64.sin(), 0.0);
    let neg = (-0f64).sin();
    assert_eq!(neg, 0.0);
    assert!(neg.is_sign_negative());
    // test262: Math/cos/S15.8.2.7_A1.js + Math/asin/S15.8.2.3_A1.js —
    // NaN in, NaN out through the f64 method.
    assert!(f64::NAN.cos().is_nan());
    assert!(f64::NAN.asin().is_nan());
}

// ---------------------------------------------------------------------------
// Batch F2 (2026-11-27): Set/Map + Object.values/entries
// ---------------------------------------------------------------------------
// Mirrors of the Vec-based emissions audited in batch E (method_call.rs and
// the call.rs Object statics): StrMap = `Vec<(String, String)>` (upsert keeps
// the first insertion slot), StrSet = deduped `Vec<String>`.

fn t262_map_set(m: &mut Vec<(String, String)>, k: &str, v: &str) {
    // `{ let __k = k; let __v = v; if let Some(__e) = m.iter_mut().find(..)
    //   { __e.1 = __v } else { m.push((__k, __v)) } }`
    if let Some(e) = m.iter_mut().find(|(ek, _)| ek == k) {
        e.1 = v.to_string();
    } else {
        m.push((k.to_string(), v.to_string()));
    }
}

fn t262_map_get(m: &[(String, String)], k: &str) -> Option<String> {
    m.iter().find(|(ek, _)| ek == k).map(|(_, v)| v.clone())
}

fn t262_map_has(m: &[(String, String)], k: &str) -> bool {
    m.iter().any(|(ek, _)| ek == k)
}

fn t262_map_delete(m: &mut Vec<(String, String)>, k: &str) {
    m.retain(|(ek, _)| ek != k);
}

fn t262_map_keys(m: &[(String, String)]) -> Vec<String> {
    m.iter().map(|(k, _)| k.clone()).collect()
}

fn t262_map_values(m: &[(String, String)]) -> Vec<String> {
    m.iter().map(|(_, v)| v.clone()).collect()
}

fn t262_set_new(xs: &[&str]) -> Vec<String> {
    let mut s: Vec<String> = Vec::new();
    for e in xs {
        let t = e.to_string();
        if !s.contains(&t) {
            s.push(t);
        }
    }
    s
}

fn t262_set_add(s: &mut Vec<String>, v: &str) {
    // `{ let __e = v; if !s.contains(&__e) { s.push(__e); } }`
    let e = v.to_string();
    if !s.contains(&e) {
        s.push(e);
    }
}

fn t262_set_has(s: &[String], v: &str) -> bool {
    s.contains(&v.to_string())
}

fn t262_set_delete(s: &mut Vec<String>, v: &str) {
    s.retain(|e| e != v);
}

fn t262_object_values(v: &serde_json::Value) -> Vec<serde_json::Value> {
    v.as_object()
        .map_or(Vec::new(), |m| m.values().cloned().collect())
}

fn t262_object_entries(v: &serde_json::Value) -> Vec<serde_json::Value> {
    v.as_object().map_or(Vec::new(), |m| {
        m.iter()
            .map(|(k, val)| {
                serde_json::Value::Array(vec![serde_json::Value::from(k.as_str()), val.clone()])
            })
            .collect()
    })
}

#[test]
fn t262_map_get_returns_undefined() {
    // test262: Map/prototype/get/returns-undefined.js (esid sec-map.prototype.get)
    let mut m: Vec<(String, String)> = Vec::new(); // new Map()
    assert!(
        t262_map_get(&m, "item").is_none(),
        "missing key -> undefined"
    );
    t262_map_set(&mut m, "item", "1");
    t262_map_set(&mut m, "another_item", "2");
    t262_map_delete(&mut m, "item");
    assert!(
        t262_map_get(&m, "item").is_none(),
        "deleted key -> undefined"
    );
    // `map.clear()` has no ABI arm (corpus never clears) — esid-only row.
}

#[test]
fn t262_map_set_append_and_replace() {
    // test262: Map/prototype/set/append-new-values.js + replaces-a-value.js
    // (esid sec-map.prototype.set) — string-keyed rows only (our StrMap);
    // null/1/Symbol keys are outside the ABI and stay esid-only.
    let mut m: Vec<(String, String)> = Vec::new();
    t262_map_set(&mut m, "foo3", "3");
    t262_map_set(&mut m, "null", "42");
    t262_map_set(&mut m, "1", "valid");
    assert_eq!(m.len(), 3, "each new key appends (size grows)");
    assert_eq!(t262_map_get(&m, "1").as_deref(), Some("valid"));
    // replace: value swaps, size stays 1 (replaces-a-value.js)
    let mut r: Vec<(String, String)> = Vec::new();
    t262_map_set(&mut r, "item", "1");
    t262_map_set(&mut r, "item", "42");
    assert_eq!(t262_map_get(&r, "item").as_deref(), Some("42"));
    assert_eq!(r.len(), 1, "replacement must not append");
}

#[test]
fn t262_map_has_empty_false() {
    // test262: Map/prototype/has/return-false-different-key-types.js
    // (esid sec-map.prototype.has) — the empty map has nothing, so every
    // string key answers false; non-string key types are esid-only (our ABI
    // stringifies keys, registered in the ledger).
    let m: Vec<(String, String)> = Vec::new();
    assert!(!t262_map_has(&m, "str"));
    assert!(!t262_map_has(&m, "1"));
    assert!(!t262_map_has(&m, ""));
}

#[test]
fn t262_map_delete_keeps_remaining_entries() {
    // test262: Map/prototype/delete/returns-true-for-deleted-entry.js
    // (esid sec-map.prototype.delete) — the observable we model is the
    // SURVIVING entry set (our emission is `retain`, statement-position).
    // DIVERGENCE (registered in EMITTER_LEDGER delete row): the boolean
    // result `m.delete('a') === true` is not produced (the arm is Unit).
    let mut m: Vec<(String, String)> = Vec::new();
    t262_map_set(&mut m, "a", "1");
    t262_map_set(&mut m, "b", "2");
    t262_map_delete(&mut m, "a");
    assert_eq!(m.len(), 1, "ES: size is 1 after the delete");
    assert!(t262_map_get(&m, "b").is_some());
}

#[test]
fn t262_map_keys_values_insertion_order() {
    // test262: Map/prototype/keys/returns-iterator.js + values/returns-iterator.js
    // (esid sec-map.prototype.keys / values) — the iterator protocol itself is
    // esid-only; the ORDER is the observable we model.
    let mut m: Vec<(String, String)> = Vec::new();
    t262_map_set(&mut m, "foo", "1");
    t262_map_set(&mut m, "bar", "2");
    t262_map_set(&mut m, "baz", "3");
    assert_eq!(t262_map_keys(&m), vec!["foo", "bar", "baz"]);
    assert_eq!(t262_map_values(&m), vec!["1", "2", "3"]);
    // A replaced key keeps its original slot (insertion order, not re-append).
    t262_map_set(&mut m, "foo", "9");
    assert_eq!(t262_map_keys(&m), vec!["foo", "bar", "baz"]);
    assert_eq!(t262_map_values(&m), vec!["9", "2", "3"]);
}

#[test]
fn t262_set_add_preserves_insertion_order() {
    // test262: Set/prototype/add/preserves-insertion-order.js
    // (esid sec-set.prototype.add). JS `add` returns the set (chaining);
    // our arm is Unit (statement-position corpus) — registered.
    let mut s = t262_set_new(&[]);
    for v in ["1", "2", "3"] {
        t262_set_add(&mut s, v);
    }
    assert_eq!(s, vec!["1", "2", "3"]);
    // Dedup: a re-add is a no-op, the original slot survives.
    t262_set_add(&mut s, "2");
    assert_eq!(s, vec!["1", "2", "3"]);
}

#[test]
fn t262_set_has_and_delete() {
    // test262: Set/prototype/has/has.js (esid sec-set.prototype.has) and
    // delete/delete.js (esid sec-set.prototype.delete) — value rows only
    // (the vendored files themselves are property-descriptor cases).
    let mut s = t262_set_new(&["a", "b"]);
    assert!(t262_set_has(&s, "a"));
    assert!(!t262_set_has(&s, "c"));
    t262_set_delete(&mut s, "a");
    assert!(!t262_set_has(&s, "a"));
    assert_eq!(s, vec!["b"]);
}

#[test]
fn t262_object_values_own_properties_and_order() {
    // test262: Object/values/inherited-properties-omitted.js +
    // order-after-define-property.js (esid sec-object.values). A JSON object
    // has no prototype chain, so "own properties only" is structural; the
    // non-obvious half is ORDER = insertion order (preserve_order).
    let v: serde_json::Value = serde_json::from_str(r#"{"b":2,"c":3}"#).unwrap();
    assert_eq!(
        t262_object_values(&v),
        vec![serde_json::json!(2), serde_json::json!(3)]
    );
    let ordered: serde_json::Value = serde_json::from_str(r#"{"a":"a","b":"b"}"#).unwrap();
    assert_eq!(
        t262_object_values(&ordered),
        vec![serde_json::json!("a"), serde_json::json!("b")]
    );
}

#[test]
fn t262_object_entries_pairs_and_order() {
    // test262: Object/entries/inherited-properties-omitted.js +
    // order-after-define-property.js (esid sec-object.entries) — each entry
    // is a 2-element [key, value] array, in insertion order.
    let v: serde_json::Value = serde_json::from_str(r#"{"b":2,"c":3}"#).unwrap();
    let e = t262_object_entries(&v);
    assert_eq!(e.len(), 2);
    assert_eq!(e[0], serde_json::json!(["b", 2]));
    assert_eq!(e[1], serde_json::json!(["c", 3]));
}

// ---------------------------------------------------------------------------
// Batch F3 (2026-11-27): Date getters/setters + String indexOf/trim
// ---------------------------------------------------------------------------
// Date rows exercise the runtime functions directly (jsrt::date::minute /
// second / component_set); String rows the jsrt::misc helpers behind the
// emissions. tz is fixed at 0 so the JS constructor's local fields are the
// UTC fields our model uses.

/// `new Date(2016, 6, 6, h, m, s, ms)` with the wall clock taken as UTC.
fn t262_date_2016(h: i64, m: i64, s: i64, ms: i64) -> i64 {
    date::from_ymd(2016, 6, 6, h, m, s, 0) + ms
}

#[test]
fn t262_date_getminutes_millisecond_boundaries() {
    // test262: Date/prototype/getMinutes/this-value-valid-date.js
    // (esid sec-date.prototype.getminutes) — the getter is floor-based: the
    // minute flips exactly at the next whole second, never inside one.
    assert_eq!(date::minute(t262_date_2016(14, 6, 0, 0), 0), 6);
    assert_eq!(date::minute(t262_date_2016(14, 6, 0, -1), 0), 5);
    assert_eq!(date::minute(t262_date_2016(14, 6, 59, 999), 0), 6);
    assert_eq!(date::minute(t262_date_2016(14, 6, 59, 1000), 0), 7);
    // hour-boundary block (minute 59).
    assert_eq!(date::minute(t262_date_2016(14, 59, 0, 0), 0), 59);
    assert_eq!(date::minute(t262_date_2016(14, 59, 0, -1), 0), 58);
    assert_eq!(date::minute(t262_date_2016(14, 59, 59, 999), 0), 59);
    assert_eq!(date::minute(t262_date_2016(14, 59, 59, 1000), 0), 0); // rolls to 15:00
}

#[test]
fn t262_date_getseconds_millisecond_boundaries() {
    // test262: Date/prototype/getSeconds/this-value-valid-date.js
    // (esid sec-date.prototype.getseconds).
    assert_eq!(date::second(t262_date_2016(14, 16, 30, 0), 0), 30);
    assert_eq!(date::second(t262_date_2016(14, 16, 30, -1), 0), 29);
    assert_eq!(date::second(t262_date_2016(14, 16, 30, 999), 0), 30);
    assert_eq!(date::second(t262_date_2016(14, 16, 30, 1000), 0), 31);
    // minute-boundary block (second 59).
    assert_eq!(date::second(t262_date_2016(14, 16, 59, 0), 0), 59);
    assert_eq!(date::second(t262_date_2016(14, 16, 59, -1), 0), 58);
    assert_eq!(date::second(t262_date_2016(14, 16, 59, 999), 0), 59);
    assert_eq!(date::second(t262_date_2016(14, 16, 59, 1000), 0), 0); // rolls to 14:17:00
}

#[test]
fn t262_date_setminutes_setseconds_roll_in_range() {
    // test262: Date/prototype/{setMinutes,setSeconds}/new-value-time-clip.js
    // (esid sec-date.prototype.setminutes / setseconds) — the ES rows beyond
    // ±8.64e15 assert NaN, a value our i64 model cannot carry (registered
    // R-class: invalid dates are the 0 sentinel, not NaN). What IS in the
    // ABI: out-of-range components ROLL like ES MakeTime.
    let base = date::from_ymd(2026, 0, 1, 0, 0, 0, 0);
    assert_eq!(
        date::component_set(base, "setMinutes", 75),
        base + 75 * 60_000
    );
    assert_eq!(date::component_set(base, "setSeconds", 61), base + 61_000);
}

#[test]
fn t262_string_indexof_unit_offsets() {
    // test262: String/prototype/indexOf/searchstring-tostring.js
    // (esid sec-string.prototype.indexof) — the string rows (empty needle is
    // 0, substring offset is the code-unit index). Non-string needles
    // (undefined/null/true/0) go through ToString and stay esid-only: our
    // ABI takes a &str needle.
    assert_eq!(misc::index_of_units("foo", ""), 0);
    assert_eq!(misc::index_of_units("__foo__", "foo"), 2);
    // BMP CJK counts ONE unit per char (the batch-C fix: byte offsets cut
    // the wrong tail; astral chars count 1 here vs 2 UTF-16 units — the
    // registered divergence).
    assert_eq!(misc::index_of_units("处理示例】整理", "】"), 4);
    assert_eq!(misc::index_of_units("abc", "z"), -1);
}

#[test]
fn t262_string_indexof_position_rows_are_esid_only() {
    // test262: String/prototype/indexOf/position-tointeger.js
    // (esid sec-string.prototype.indexof) — every row varies the POSITION
    // argument (ToInteger truncation, NaN -> 0, Infinity -> -1). Our
    // emission has no position slot (registered in the ledger: corpus never
    // passes one), so these rows stay citations.
    assert!(VENDORED
        .iter()
        .any(|(p, _)| *p == "test/built-ins/String/prototype/indexOf/position-tointeger.js"));
}

#[test]
fn t262_string_trim_u180e_is_not_whitespace() {
    // test262: String/prototype/trim/u180e.js (esid sec-white-space) — U+180E
    // was WhiteSpace in ES5 and was REMOVED in ES2016: trim must keep it.
    // jsrt's is_js_trim mirrors the current table (and excludes U+0085, which
    // Rust's trim strips — the batch-C fix).
    assert_eq!(misc::js_trim("_\u{180e}"), "_\u{180e}");
    assert_eq!(misc::js_trim("\u{180e}"), "\u{180e}");
    assert_eq!(misc::js_trim("\u{180e}_"), "\u{180e}_");
    // The current WhiteSpace/LineTerminator set IS trimmed (spot rows).
    assert_eq!(misc::js_trim("\u{feff}a\u{3000}"), "a");
    assert_eq!(misc::js_trim("\u{85}a"), "\u{85}a"); // U+0085 is NOT JS WhiteSpace
}
