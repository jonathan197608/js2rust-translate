# test262 vendored snapshot (S3)

Selected cases from <https://github.com/tc39/test262> at `main`
(fetched 2026-11-01; per-file blob SHAs below). This is a VENDORED
SUBSET — no network access is ever performed from tests; refreshing is a
manual, review-gated operation.

## Why these files

Phase 4 / S3 of the semantic verification plan (see the roadmap verdict 2,
private corpus repo, and the workspace doc § S3): the
suite cross-checks the S1/S2 human-reviewed expectations against TC39's
own assertions, and backfills the `esid` column of
`crates/docs/SEMANTIC_ANCHORS.toml` with the official test262 section ids.

## Listing (repo-relative paths)

| File (test262 path) | blob SHA | disposition |
|---|---|---|
| test/annexB/built-ins/escape/empty-string.js | b71660b60b58295bc9fc3e6c5b913d7d93ca5c14 | asserted |
| test/annexB/built-ins/escape/escape-above.js | 46a183c9aea3c1dbc3c7b977cd7a39de8288d991 | asserted |
| test/annexB/built-ins/escape/escape-above-astral.js | 0cbba08d697efc67d247a844b58e5ab6455fcb38 | asserted (divergence found) |
| test/annexB/built-ins/escape/escape-below.js | ee805af850e16aa82e55693ac0eec9a27b8b8897 | asserted |
| test/annexB/built-ins/escape/unmodified.js | fbaa33f3b496d28532fc1eccabea876f128a3c14 | asserted |
| test/built-ins/Math/round/S15.8.2.15_A1.js | fetched (round dir, 2026-11-01) | asserted |
| test/built-ins/Math/round/S15.8.2.15_A2.js | fetched | asserted |
| test/built-ins/Math/round/S15.8.2.15_A3.js | fetched | asserted |
| test/built-ins/Math/round/S15.8.2.15_A4.js | fetched | asserted |
| test/built-ins/Math/round/S15.8.2.15_A5.js | fetched | asserted |
| test/built-ins/Math/round/S15.8.2.15_A6.js | fetched | asserted |
| test/built-ins/Math/round/S15.8.2.15_A7.js | fetched | asserted (half-case) |
| test/built-ins/encodeURIComponent/S15.1.3.4_A5.1.js … A5.7.js | fetched | esid only (property-model domain — our ABI has no JS object metadata) |
| test/built-ins/decodeURIComponent/S15.1.3.2_A5.1.js … A5.3.js | fetched | esid only (same reason) |
| test/built-ins/Date/parse/without-utc-offset.js | 78125ca0d12201dc891e331f55f560a4bc37048f | esid only (host-timezone model — our wall-clock design is a recorded R-class choice) |
| test/built-ins/Date/parse/zero.js | 3bee3fb5881cb7a8942db038bc7aeac6d9890f55 | esid only (depends on Date.prototype.toString round-trip) |
| test/annexB/built-ins/unescape/four.js | fetched (annexB unescape dir, 2026-11-01) | asserted |
| test/annexB/built-ins/unescape/two.js | fetched | asserted |
| test/annexB/built-ins/unescape/two-ignore-non-hex.js | fetched | asserted |
| test/annexB/built-ins/unescape/four-ignore-bad-u.js | fetched | asserted |
| test/annexB/built-ins/unescape/empty-string.js | fetched | asserted |

## Batch F1 (2026-11-27) — Number statics / global coercion / Math trig

Fetched at `main` on 2026-11-27 (blob SHAs not recorded for this batch —
fetched copy is the source of truth; refresh is review-gated).

| File (test262 path) | disposition |
|---|---|
| test/built-ins/Number/isInteger/{integers,nan,infinity,non-integers}.js | asserted (fract()==0 arm) |
| test/built-ins/Number/isInteger/arg-is-not-number.js | esid only (argument types outside our ABI; the OptNum `undefined` row is asserted) |
| test/built-ins/Number/isSafeInteger/{safe-integers,not-safe-integer,not-integer,nan}.js | asserted (2^53-1 bound + is_finite) |
| test/built-ins/Number/isNaN/{nan,not-nan}.js | asserted |
| test/built-ins/Number/S15.7.1.1_A1.js | asserted — found a REAL divergence: `Number("INFINITY")`/`"infinity"` were Infinity via Rust's case-insensitive parser; fixed in `str_to_js_number` (only exact `Infinity`; `1e999` overflow stays Infinity) |
| test/built-ins/Number/S15.7.1.1_A2.js | asserted (`Number()` = +0 via the empty text) |
| test/built-ins/isNaN/{return-false-not-nan-numbers,return-true-nan}.js | asserted for non-zero / Float operands; the Num `==0` zero-fold is pinned as a registered divergence (ES false, ours true) |
| test/built-ins/isNaN/tonumber-operations.js | asserted for the string rows (`""`=false, `"Infinity"`=false — the batch-E fix); Bool/null/array rows outside the ABI |
| test/built-ins/String/S15.5.1.1_A1_T10.js | asserted (`String(1)`/`String(-1)`) |
| test/built-ins/String/S15.5.1.1_A1_T4.js | divergent pinned (`String(undefined)`: ES "undefined", ours "") |
| test/built-ins/Math/max/zeros.js | asserted on non-sign rows; the -0 rows are pinned as a registered divergence (i64 fold loses the zero sign) |
| test/built-ins/Math/min/zeros.js | same as max |
| test/built-ins/Math/max/S15.8.2.11_A1.js, min/S15.8.2.12_A1.js | esid only (no-arg form is rejected at translation, fail-closed) |
| test/built-ins/Math/sin/zero.js | asserted (`f64::sin` keeps the ±0 sign) |
| test/built-ins/Math/cos/S15.8.2.7_A1.js, asin/S15.8.2.3_A1.js | asserted (NaN in, NaN out) |

## Batch F2 (2026-11-27) — Set/Map + Object.values/entries

Fetched at `main` on 2026-11-27.

| File (test262 path) | disposition |
|---|---|
| test/built-ins/Map/prototype/get/{get,returns-undefined}.js | asserted (missing/deleted key -> undefined = our None) |
| test/built-ins/Map/prototype/set/{append-new-values,replaces-a-value}.js | asserted on the string-keyed rows (append grows, replace keeps the slot); null/number/Symbol keys outside the string-key ABI |
| test/built-ins/Map/prototype/has/{has,return-false-different-key-types}.js | asserted on string keys; the vendored `has.js` itself is a property-descriptor case (esid only) |
| test/built-ins/Map/prototype/delete/{delete,returns-true-for-deleted-entry}.js | surviving-set semantics asserted; the BOOLEAN result is a registered divergence (our arm is Unit); `delete.js` itself is esid only |
| test/built-ins/Map/prototype/{keys,values}/{keys,returns-iterator}.js | insertion ORDER asserted; the iterator protocol rows are esid only |
| test/built-ins/Set/prototype/add/{add,preserves-insertion-order}.js | asserted (dedup + insertion order); `add` returning the set is a registered divergence (Unit) |
| test/built-ins/Set/prototype/has/has.js, delete/delete.js | value rows asserted (`has.js` file itself is a property-descriptor case) |
| test/built-ins/Object/{values,entries}/{inherited-properties-omitted,order-after-define-property}.js | asserted (own properties only = structural for a JSON object; ORDER = insertion order via preserve_order) |

## Batch F3 (2026-11-27) — Date getters/setters + String indexOf/trim

Fetched at `main` on 2026-11-27.

| File (test262 path) | disposition |
|---|---|
| test/built-ins/Date/prototype/getMinutes/this-value-valid-date.js | asserted — every millisecond-boundary row (minute flips only at the next whole second; hour-boundary rolls) |
| test/built-ins/Date/prototype/getSeconds/this-value-valid-date.js | asserted (same boundary shape) |
| test/built-ins/Date/prototype/{setMinutes,setSeconds}/new-value-time-clip.js | esid only for the ±8.64e15 rows (ES: NaN — our i64 model has no NaN, registered R-class); the in-range ROLL semantics are asserted |
| test/built-ins/String/prototype/indexOf/searchstring-tostring.js | asserted for the string rows (empty needle = 0, code-unit offset; a CJK row is added from the batch-C fix) |
| test/built-ins/String/prototype/indexOf/position-tointeger.js | esid only (no position slot in our ABI) |
| test/built-ins/String/prototype/indexOf/S15.5.4.7_A1_T1.js, _T2.js | esid only (boxed-`this` coercion — outside the free-function ABI) |
| test/built-ins/String/prototype/slice/S15.5.4.13_A1_T1.js, _T2.js | esid only (same reason) |
| test/built-ins/String/prototype/trim/15.5.4.20-0-1.js, 1-1.js | esid only (property/this-coercion rows) |
| test/built-ins/String/prototype/trim/u180e.js | asserted — U+180E left the WhiteSpace set in ES2016 and must NOT be trimmed (jsrt's table excludes it; U+0085 stays too) |

## License

Each vendored file carries its original V8 / Sputnik / Microsoft / Sony
copyright header, governed by the BSD license found in the test262
repository's LICENSE file (reproduced as `LICENSE-test262.txt` here).

> AI生成
