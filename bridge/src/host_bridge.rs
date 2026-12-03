//! host_bridge.rs — the Host ABI value boundary (JSON → static Rust type).
//!
//! A host fn answers with a `serde_json::Value`, but the Rust local it is
//! assigned into was already declared with a static type. These helpers apply
//! **JS** coercion rules in that direction:
//!
//! - null/undefined → `""` / `0` / `false` (an absent value is falsy and
//!   stringifies to `"undefined"`, but `""` is never observable as truthy, so
//!   the empty string is the shape-preserving choice);
//! - an array read as a string → `join(",")` (JS `Array.prototype.toString`);
//! - an object read as a string → `""` (every corpus site is a template slot,
//!   where `[object Object]` would be worse than the empty string).
//!
//! The `Dynamic` half of this module (`json_to_dyn` / `dyn_to_*`) is gone:
//! the Host ABI speaks `serde_json::Value` end to end, so a helper argument is
//! already the `Value` these coercions consume. The four boundary rules that
//! changed shape when the Rhai round-trip disappeared (bool→int, string
//! trimming, array/object→string, strict-bool → JS truthiness) are pinned by
//! [`tests::value_boundary_coercion_matches_js`].

use serde_json::{Map, Value};

/// `Value` → `String` with JS coercion.
pub fn json_to_js_string(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Array(a) => a
            .iter()
            .map(json_to_js_string)
            .collect::<Vec<_>>()
            .join(","),
        Value::Object(_) => String::new(),
    }
}

/// `Value` → `Option<String>`; null (JS `undefined`/`null`) → `None`.
pub fn json_to_js_opt_string(v: &Value) -> Option<String> {
    match v {
        Value::Null => None,
        other => Some(json_to_js_string(other)),
    }
}

/// `Value` → `i64` with JS `Number()` coercion (numeric strings parse).
pub fn json_to_js_int(v: &Value) -> i64 {
    match v {
        Value::Number(n) => n
            .as_i64()
            .unwrap_or_else(|| n.as_f64().map(|f| f as i64).unwrap_or(0)),
        Value::Bool(b) => i64::from(*b),
        Value::String(s) => s.trim().parse().unwrap_or(0),
        _ => 0,
    }
}

/// `Value` → `Option<i64>`; null → `None`.
pub fn json_to_js_opt_int(v: &Value) -> Option<i64> {
    match v {
        Value::Null => None,
        other => Some(json_to_js_int(other)),
    }
}

/// `Value` → `f64` with JS `Number()` coercion.
pub fn json_to_js_float(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(0.0),
        Value::Bool(b) => f64::from(u8::from(*b)),
        Value::String(s) => str_to_js_number(s),
        _ => 0.0,
    }
}

/// `&str` → `f64` with the JS `StringToNumber` contract.
///
/// Surrounding whitespace is ignored via the JS TrimString set (ES 21.1.1.1
/// step 2 — U+FEFF stripped like JS; U+0085 kept, so `Number("\u{85}42")` is
/// NaN exactly like JS, while Rust's `str::trim` did the opposite on both
/// edges), the empty / all-blank string is 0 and a leading `+` is allowed
/// (`Number("+5")` is 5). Anything else unparsable is **NaN, not 0** —
/// `Number("abc")` is NaN in JS, and the difference is observable at every
/// site that later tests `isNaN(...)` or does arithmetic on the result. The
/// fractional part always survives (`Number("1.5")` is 1.5, unlike
/// `parseInt`).
///
/// Non-finite spellings follow JS, not Rust: Rust's `f64::from_str` accepts
/// `inf`/`infinity` case-insensitively, while `StringToNumber` accepts ONLY
/// the exact `Infinity` (optionally signed) — `Number("INFINITY")` is NaN in
/// JS (test262: test/built-ins/Number/S15.7.1.1_A1.js). An exponent overflow
/// (`1e999`) is still Infinity in JS, so the check keys on the spelling, not
/// on the parsed value. Registered: a `0x`/`0b`/`0o` prefix (JS parses hex/
/// octal/binary) is not handled — the corpus numbers are decimal text.
///
/// ES: 21.1.1.1 Number ( value ) — StringToNumber
pub fn str_to_js_number(s: &str) -> f64 {
    let t = crate::jsrt::misc::js_trim(s);
    if t.is_empty() {
        return 0.0;
    }
    let t = t.strip_prefix('+').unwrap_or(t.as_str());
    let v = t.parse::<f64>().unwrap_or(f64::NAN);
    if v.is_infinite() {
        // Valid spellings: the exact `Infinity` word, or a numeric literal
        // whose only letters are exponent markers (`1e999` overflows to
        // Infinity in JS too).
        let letters: String = t.chars().filter(|c| c.is_ascii_alphabetic()).collect();
        let numeric_literal = letters.chars().all(|c| c == 'e' || c == 'E');
        if letters != "Infinity" && !numeric_literal {
            return f64::NAN;
        }
    }
    v
}

/// `f64` → `Value` with JS number identity.
///
/// JS has one Number type, so the value `Number("1000")` produces is the same
/// value as the literal `1000` and `JSON.stringify` prints `1000`. A Rust
/// `f64` that came through a float-producing path (`Number`, `parseFloat`,
/// `/`) must therefore come back as a JSON INTEGER when it is integral —
/// otherwise every consumer that reads the result back with `as_i64()` sees
/// `None` and silently gets 0 (routes/77 `Math.max(textToNumber(..))`). A
/// real fraction, NaN and anything outside the i64 range stay f64.
pub fn js_number_value(n: f64) -> Value {
    if n.is_finite() && n.fract() == 0.0 && n >= i64::MIN as f64 && n < i64::MAX as f64 {
        Value::from(n as i64)
    } else {
        Value::from(n)
    }
}

/// `Value` → `bool` with JS truthiness (`""`, `0`, `null` are falsy).
///
/// An empty ARRAY is truthy in JS (arrays are objects; `[] || false` keeps
/// `[]`, `if ([])` enters). The earlier `!a.is_empty()` arm made `[]` falsy,
/// silently inverting every bare `if (jsonArr)` guard and `arr || fallback`
/// reassignment on empty results (38质检预占 `resp.iccids || false` returned
/// -1 instead of taking the no-serial-number branch; routes/77 `resp2?.rows`
/// skipped the 名单制 branch).
pub fn json_to_js_bool(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Value::String(s) => !s.is_empty(),
        Value::Array(_) => true,
        Value::Object(_) => true,
    }
}

/// `Value` → `Vec<String>`; a non-array collapses to an empty list.
pub fn json_to_js_string_vec(v: &Value) -> Vec<String> {
    match v {
        Value::Array(a) => a.iter().map(json_to_js_string).collect(),
        _ => Vec::new(),
    }
}

/// `Value` → `Vec<serde_json::Value>`; a non-array collapses to an empty list.
pub fn json_to_js_value_vec(v: &Value) -> Vec<Value> {
    match v {
        Value::Array(a) => a.clone(),
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// JSON chain access (the `a.b[0].c` lowering)
// ---------------------------------------------------------------------------
//
// A translated member chain used to emit one closure per link:
//
//     resp.get("result").and_then(|v| v.get("freezeStatus"))
//         .and_then(|v| v.as_str()).map(|s| s.to_string())
//
// That is 1,593 `and_then(|v| v.get(` occurrences across the corpus, plus a
// second, separately-written leaf conversion at each of the six emit sites.
// The primitives below collapse the walk into one call over a stack-allocated
// path slice and give every leaf **one** implementation.
//
// Deliberately tiny names: they expand to ~20 characters of the product and
// never shadow anything (the translator treats them as reserved words and
// renames any JS binding that would collide — see `RESERVED` in
// `rust_translator::expr`). `S` itself is not reserved: a type name and a
// local live in different namespaces, and `S` only appears in the `use` line.
//
// No `Value::pointer`: JSON Pointer needs `/` and `~` escaping and cannot
// express a runtime key. `get`/`get_mut` match the old chains link for link.

/// One path segment: a static-or-runtime key, or an array index.
#[derive(Clone, Copy)]
pub enum S<'a> {
    /// `Value::get(&str)` — a static field or a runtime string key.
    K(&'a str),
    /// `Value::get(usize)` — a static or runtime array index.
    X(usize),
}

/// Walk `path` from `v`; a missing member or a type mismatch yields `None`.
pub fn g<'v>(v: &'v Value, path: &[S<'_>]) -> Option<&'v Value> {
    let mut cur = v;
    for seg in path {
        cur = match seg {
            S::K(k) => cur.get(*k)?,
            S::X(i) => cur.get(*i)?,
        };
    }
    Some(cur)
}

/// [`g`] with an `Option` entry: the base of a chain can itself be optional
/// (a `find()` result, a kept `Option<Value>` leaf, a `Vec<Value>` element).
pub fn go<'v>(v: Option<&'v Value>, path: &[S<'_>]) -> Option<&'v Value> {
    v.and_then(|v| g(v, path))
}

/// Mutable [`g`]: a nested slot written in place (`m[k][i] = v`, `.push(x)`).
pub fn gm<'v>(v: &'v mut Value, path: &[S<'_>]) -> Option<&'v mut Value> {
    let mut cur = v;
    for seg in path {
        cur = match seg {
            S::K(k) => cur.get_mut(*k)?,
            S::X(i) => cur.get_mut(*i)?,
        };
    }
    Some(cur)
}

/// String leaf (`OptStr`): a non-string leaf is `None`, **not** `""`.
/// Any "helpful" empty-string fallback changes truthiness and comparisons.
pub fn u(v: Option<&Value>) -> Option<String> {
    v.and_then(|v| v.as_str()).map(|s| s.to_string())
}

/// Numeric leaf (`OptNum`): integer first, then a float truncated toward zero
/// — `1.9` must read as `1`, not `None`.
pub fn un(v: Option<&Value>) -> Option<i64> {
    v.and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)))
}

/// String leaf, `total` variant (lib layer only): a non-string leaf renders as
/// its JSON text instead of collapsing to `None`. The redis helpers need it
/// (`res.incr` is a number, `res.lrange` is a list). Routes keep `u`.
pub fn ut(v: Option<&Value>) -> Option<String> {
    // JSON `null` is NOT a string leaf: it must fall through to the caller's
    // `||` fallback (JS `x || "NULL"` with x = null picks "NULL"; the old
    // `other.to_string()` arm stringified it into the truthy `"null"`).
    v.and_then(|v| match v {
        Value::String(s) => Some(s.clone()),
        Value::Null => None,
        other => Some(other.to_string()),
    })
}

/// Kept `Value` leaf — the owned `Option<Value>` shape (`.cloned()`).
pub fn j(v: Option<&Value>) -> Option<Value> {
    v.cloned()
}

/// `Json` leaf: a missing member becomes `null` (JS `undefined` -> null).
pub fn w(v: Option<&Value>) -> Value {
    v.cloned().unwrap_or(Value::Null)
}

/// Borrow-serialize an arbitrary value into a `Value`, `Null` on failure.
///
/// The object/array literal emitter used to spell this out at every dynamic
/// leaf: `(serde_json::to_value(&(x)).unwrap_or(serde_json::Value::Null))`.
/// That is 60 characters of boilerplate per property, and it pushed every
/// `(key, value)` pair in the emitted `o([..])` past the line limit. Same
/// `Option<T>`-as-null semantics as before (`None` serializes to `Null`).
pub fn sv<T: serde::Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

/// JSON object from `(key, value)` pairs, in **argument order**.
///
/// This replaces the `serde_json::json!({...})` literal the object emitter
/// used to expand: a JS object literal evaluates its properties in source
/// order (side effects included) and a duplicate key keeps the last value,
/// which is exactly what sequential `Map::insert` does.
///
/// The reason it is a function and not the macro: rustfmt and prettyplease
/// never wrap macro token trees, so a 350-key map literal stays one
/// unbounded line. A plain call wraps like any other expression.
/// Render a JSON object as a GraphQL **input literal** —
/// util.js `objectToScript(obj)`: keys bare, values JSON-encoded,
/// falsy-before-marshal members dropped (`null`, `false`, numeric `0`).
/// NOT `serde_json::to_string`: the save documents are GraphQL object
/// literals, not JSON (`fee_name:"月租"` has an unquoted key).
pub fn object_to_script(v: &Value) -> String {
    let items: Vec<String> = v
        .as_object()
        .map(|m| {
            m.iter()
                .filter(|(_, v)| match v {
                    Value::Null => false,
                    Value::Bool(false) => false,
                    Value::Number(n) => n.as_i64() != Some(0),
                    _ => true,
                })
                .map(|(k, v)| format!("{}:{}", k, serde_json::to_string(v).unwrap_or_default()))
                .collect()
        })
        .unwrap_or_default();
    format!("\n{{\n{}\n}}\n", items.join("\n"))
}

/// `util.js objectArrayToScript(objs)` — [`object_to_script`] over each
/// element of a JSON array, concatenated inside one `[..]`.
pub fn object_array_to_script(v: &Value) -> String {
    let mut out = String::from("[");
    if let Value::Array(items) = v {
        for item in items {
            if item.is_object() {
                out.push_str(&object_to_script(item));
            }
        }
    }
    out.push(']');
    out
}
pub fn o<const N: usize>(pairs: [(&str, Value); N]) -> Value {
    let mut m = Map::with_capacity(N);
    for (k, v) in pairs {
        m.insert(k.to_string(), v);
    }
    Value::Object(m)
}

/// JS `n.toString(36)` for an INTEGER — lowercase base-36 digits (0-9a-z),
/// `-` prefix when negative, `"0"` for zero (routes/91 generateUUID).
pub fn to_base36(n: i64) -> String {
    if n == 0 {
        return "0".to_string();
    }
    let mut digits = Vec::new();
    let mut x = n.unsigned_abs();
    while x > 0 {
        digits.push(std::char::from_digit((x % 36) as u32, 36).unwrap());
        x /= 36;
    }
    let mut s: String = digits.into_iter().rev().collect();
    if n < 0 {
        s.insert(0, '-');
    }
    s
}

/// JS `x.toString(36)` for a DOUBLE — integer part in base 36, then up to
/// 13 fraction digits from the multiply-by-radix expansion. The corpus
/// shape is `Math.random().toString(36).substring(2, 15)` (routes/91):
/// random id material, so the first 13 fraction digits are what matters
/// (V8's shortest-round-trip expansion may stop earlier; the id semantics
/// are unaffected).
pub fn js_to_base36_f64(x: f64) -> String {
    if x.fract() == 0.0 && x.abs() < 9.007_199_254_740_992e15 {
        return to_base36(x as i64);
    }
    let neg = x < 0.0;
    let x = x.abs();
    let mut s = to_base36(x.floor() as i64);
    let mut frac = x.fract();
    if frac > 0.0 {
        s.push('.');
        for _ in 0..13 {
            frac *= 36.0;
            let d = (frac.floor() as u32).min(35);
            s.push(std::char::from_digit(d, 36).unwrap());
            frac -= d as f64;
            if frac <= 0.0 {
                break;
            }
        }
    }
    if neg {
        s.insert(0, '-');
    }
    s
}

#[cfg(test)]
mod script_render_tests {
    use super::*;

    #[test]
    fn object_to_script_matches_the_handwritten_corpus_version() {
        let v: Value = serde_json::from_str(
            r#"{"fee_name":"月租","fee_amount":"NULL","n":0,"flag":false,"gone":null}"#,
        )
        .unwrap();
        let out = object_to_script(&v);
        // serde_json runs with preserve_order: keys come out in INSERTION
        // order, exactly the `for (const key in obj)` order of util.js
        // objectToScript over the order_data.js literal (fee_name first,
        // updateMonthlyFeeItems). Falsy members (0 / false / null) drop,
        // same as the JS guard `!obj[key] && obj[key] !== "" && !== 0`.
        let want = concat!(
            "\n{\n",
            r#"fee_name:"月租""#,
            "\n",
            r#"fee_amount:"NULL""#,
            "\n}\n"
        );
        assert_eq!(out, want);
    }

    #[test]
    fn object_array_to_script_concatenates_objects() {
        let v: Value = serde_json::from_str(r#"[{"a":"1"},{"b":"2"}]"#).unwrap();
        let out = object_array_to_script(&v);
        let want = concat!("[\n{\n", r#"a:"1""#, "\n}\n\n{\n", r#"b:"2""#, "\n}\n]");
        assert_eq!(out, want);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_js_string_joins_arrays() {
        // JS `[1,2].toString()` === "1,2" and `${["a","b"]}` === "a,b".
        assert_eq!(json_to_js_string(&serde_json::json!(["a", "b"])), "a,b");
        assert_eq!(json_to_js_string(&serde_json::json!([1, 2])), "1,2");
        assert_eq!(json_to_js_string(&serde_json::json!(null)), "");
        assert_eq!(json_to_js_string(&serde_json::json!(true)), "true");
        assert_eq!(json_to_js_string(&serde_json::json!(1.5)), "1.5");
        assert_eq!(json_to_js_string(&serde_json::json!("x")), "x");
    }

    #[test]
    fn json_js_numeric_and_bool_coercions_match_js() {
        assert_eq!(json_to_js_int(&serde_json::json!("12")), 12);
        assert_eq!(json_to_js_int(&serde_json::json!(1.9)), 1);
        assert_eq!(json_to_js_int(&serde_json::json!(null)), 0);
        assert_eq!(json_to_js_opt_int(&serde_json::json!(null)), None);
        assert_eq!(json_to_js_opt_int(&serde_json::json!(3)), Some(3));
        assert_eq!(json_to_js_float(&serde_json::json!("1.5")), 1.5);
        // JS truthiness: "", 0, null are falsy; [] is truthy but an empty
        // list never reaches a `bool` slot in the corpus, so the array arm
        // keeps the plain `!is_empty()` reading.
        assert!(!json_to_js_bool(&serde_json::json!("")));
        assert!(!json_to_js_bool(&serde_json::json!(0)));
        assert!(!json_to_js_bool(&serde_json::json!(null)));
        assert!(json_to_js_bool(&serde_json::json!("0")));
        assert!(json_to_js_bool(&serde_json::json!({})));
    }

    /// Batch4 #2: JS `Number(text)` — the fraction survives, blank is 0 and
    /// an unparsable text is NaN (which `isNaN(..)` must see).
    #[test]
    fn str_to_js_number_matches_js_to_number() {
        assert_eq!(str_to_js_number("1000"), 1000.0);
        assert_eq!(str_to_js_number("1000.5"), 1000.5);
        assert_eq!(str_to_js_number(" 42 "), 42.0);
        assert_eq!(str_to_js_number(""), 0.0);
        assert_eq!(str_to_js_number("   "), 0.0);
        assert_eq!(str_to_js_number("+5"), 5.0);
        assert_eq!(str_to_js_number("-5.25"), -5.25);
        assert!(str_to_js_number("abc").is_nan());
        assert!(str_to_js_number("12abc").is_nan());
        // ES 21.1.1.1 TrimString set: U+FEFF (BOM) IS trimmed like JS; U+0085
        // is NOT JS whitespace, so it poisons the parse to NaN like JS —
        // `str::trim` would have done exactly the opposite on both edges.
        assert_eq!(str_to_js_number("\u{feff}42"), 42.0);
        assert!(str_to_js_number("\u{85}42").is_nan());
        // Non-finite spellings (batch F1, test262 S15.7.1.1_A1): JS accepts
        // ONLY the exact `Infinity` word; Rust's parser is case-insensitive
        // and also takes `inf`, so those must map to NaN like JS.
        assert_eq!(str_to_js_number("Infinity"), f64::INFINITY);
        assert_eq!(str_to_js_number("-Infinity"), f64::NEG_INFINITY);
        assert_eq!(str_to_js_number("+Infinity"), f64::INFINITY);
        assert!(str_to_js_number("INFINITY").is_nan());
        assert!(str_to_js_number("infinity").is_nan());
        assert!(str_to_js_number("inf").is_nan());
        // An exponent overflow is Infinity in JS (StringToNumber rounds the
        // mathematical value up), so the spelling check must not touch it.
        assert_eq!(str_to_js_number("1e999"), f64::INFINITY);
        assert_eq!(str_to_js_number("1E999"), f64::INFINITY);
    }

    /// Batch4 #2: one JS Number type — an integral f64 must keep the integer
    /// JSON shape so `as_i64()` readers still see the value (routes/77
    /// `Math.max(textToNumber(..))`).
    #[test]
    fn js_number_value_keeps_js_number_identity() {
        assert_eq!(js_number_value(1000.0), serde_json::json!(1000));
        assert_eq!(js_number_value(-3.0), serde_json::json!(-3));
        assert_eq!(js_number_value(1.5), serde_json::json!(1.5));
        assert_eq!(js_number_value(0.0), serde_json::json!(0));
        // NaN has no JSON number form: `JSON.stringify(NaN)` is "null", which is
        // exactly what `Value::from(f64::NAN)` produces.
        assert!(js_number_value(f64::NAN).is_null());
        assert_eq!(js_number_value(1000.0).as_i64(), Some(1000));
    }

    #[test]
    fn json_js_vec_coercions_collapse_non_arrays() {
        assert_eq!(
            json_to_js_string_vec(&serde_json::json!(["a", 1, null])),
            vec!["a".to_string(), "1".to_string(), String::new()]
        );
        assert!(json_to_js_string_vec(&serde_json::json!("x")).is_empty());
        assert_eq!(json_to_js_value_vec(&serde_json::json!([1, "b"])).len(), 2);
        assert!(json_to_js_value_vec(&serde_json::json!(null)).is_empty());
    }

    /// The four places where dropping the `Dynamic` round-trip **changed
    /// behaviour** compared to the old `dyn_to_*` (see
    /// `crates/docs/archive/DESIGN_drop_rhai_dynamic.md` §4.6). Each row is an intentional
    /// move from "Rust-strict" to "JS semantics", not an accidental drift —
    /// a future refactor that "tightens" these back must fail here.
    ///
    /// Unreachable in correct generated code: the translator marshals by
    /// static `JsType`, so a value always lands on the arm that matches its
    /// own type. They are reachable only from a hand-written `impl Host` that
    /// returns a differently-typed value than the config declares.
    #[test]
    fn value_boundary_coercion_matches_js() {
        // ① bool → int: old `dyn_to_i64` gave 0 for `true` (no bool arm);
        //    JS `Number(true)` is 1.
        assert_eq!(json_to_js_int(&serde_json::json!(true)), 1);
        assert_eq!(json_to_js_int(&serde_json::json!(false)), 0);

        // ② string → int: old `dyn_to_i64` parsed the raw string, so `" 12 "`
        //    became 0; JS `Number(" 12 ")` trims first and gives 12.
        assert_eq!(json_to_js_int(&serde_json::json!(" 12 ")), 12);

        // ③ array/object → string: old `dyn_to_str` used `Dynamic::to_string()`
        //    (rhai debug-ish rendering); JS uses `join(",")` for arrays and
        //    `"[object Object]"` for objects (rendered as "" here).
        assert_eq!(json_to_js_string(&serde_json::json!([1, 2])), "1,2");
        assert_eq!(json_to_js_string(&serde_json::json!({ "k": 1 })), "");

        // ④ strict bool → JS truthiness: old `dyn_to_bool` was
        //    `as_bool().unwrap_or(false)`, so a non-empty string was false;
        //    JS treats it as truthy.
        assert!(json_to_js_bool(&serde_json::json!("x")));
        assert!(!json_to_js_bool(&serde_json::json!("")));
    }

    // --- JSON chain primitives -------------------------------------------

    fn sample() -> Value {
        serde_json::json!({
            "result": { "freezeStatus": "frozen", "count": 3, "ratio": 1.9,
                        "items": [ { "id": "a" }, { "id": "b" } ] },
            "list": [10, 20],
            "nil": null
        })
    }

    #[test]
    fn g_walks_keys_and_indices_and_misses_cleanly() {
        let v = sample();
        assert_eq!(
            g(&v, &[S::K("result"), S::K("freezeStatus")]).and_then(Value::as_str),
            Some("frozen")
        );
        assert_eq!(
            g(&v, &[S::K("result"), S::K("items"), S::X(1), S::K("id")]).and_then(Value::as_str),
            Some("b")
        );
        assert!(g(&v, &[S::X(0)]).is_none(), "object has no index 0");
        assert!(g(&v, &[S::K("result"), S::K("nope")]).is_none());
        // A type mismatch mid-path is a miss, not a panic.
        assert!(g(&v, &[S::K("freezeStatus"), S::K("x")]).is_none());
        assert!(g(&v, &[]).is_some(), "empty path is the value itself");
    }

    #[test]
    fn go_takes_the_option_entry() {
        let v = sample();
        assert_eq!(
            go(v.get("result"), &[S::K("count")]).and_then(Value::as_i64),
            Some(3)
        );
        assert!(go(v.get("missing"), &[S::K("count")]).is_none());
        assert!(go(None, &[S::K("count")]).is_none());
        assert!(go(Some(&v), &[]).is_some());
    }

    #[test]
    fn gm_writes_in_place() {
        let mut v = sample();
        *gm(&mut v, &[S::K("result"), S::K("count")]).unwrap() = Value::from(4);
        assert_eq!(v["result"]["count"], Value::from(4));
        *gm(&mut v, &[S::K("list"), S::X(1)]).unwrap() = Value::from(21);
        assert_eq!(v["list"][1], Value::from(21));
        assert!(gm(&mut v, &[S::K("result"), S::K("nope")]).is_none());
        // Empty path: the root itself (the `Some(&mut root)` branch).
        *gm(&mut v, &[]).unwrap() = Value::from(1);
        assert_eq!(v, Value::from(1));
    }

    /// A `for` loop over `gm` must be able to re-borrow the root every
    /// iteration — this is the shape the mutable chain builder emits, and it
    /// is the one that would break if `gm` ever returned a longer-lived
    /// reference (NLL).
    #[test]
    fn gm_reborrows_once_per_iteration() {
        let mut v = sample();
        for i in 0..2usize {
            let slot = gm(
                &mut v,
                &[S::K("result"), S::K("items"), S::X(i), S::K("id")],
            );
            if let Some(slot) = slot {
                *slot = Value::from(format!("z{i}"));
            }
        }
        assert_eq!(v["result"]["items"][0]["id"], Value::from("z0"));
        assert_eq!(v["result"]["items"][1]["id"], Value::from("z1"));
    }

    #[test]
    fn leaves_have_one_implementation_each() {
        let v = sample();
        let leaf = |path: &[S<'_>]| g(&v, path);

        // u: a non-string leaf is None (never ""), a missing leaf is None.
        assert_eq!(
            u(leaf(&[S::K("result"), S::K("freezeStatus")])).as_deref(),
            Some("frozen")
        );
        assert_eq!(u(leaf(&[S::K("result"), S::K("count")])), None);
        assert_eq!(u(leaf(&[S::K("nil")])), None);
        assert_eq!(u(leaf(&[S::K("nope")])), None);

        // un: int, then float truncated toward zero, never a string parse.
        assert_eq!(un(leaf(&[S::K("result"), S::K("count")])), Some(3));
        assert_eq!(un(leaf(&[S::K("result"), S::K("ratio")])), Some(1));
        assert_eq!(un(leaf(&[S::K("result"), S::K("freezeStatus")])), None);
        assert_eq!(un(None), None);

        // ut: the lib-layer `total` variant renders non-strings as JSON text.
        assert_eq!(
            ut(leaf(&[S::K("result"), S::K("count")])).as_deref(),
            Some("3")
        );
        assert_eq!(
            ut(leaf(&[S::K("list")])).as_deref(),
            Some("[10,20]"),
            "a list renders as its JSON text"
        );
        assert_eq!(ut(leaf(&[S::K("nope")])), None);

        // j / w: keep the leaf as an owned Value; missing is None / null.
        assert_eq!(j(leaf(&[S::K("list")])), Some(serde_json::json!([10, 20])));
        assert_eq!(j(leaf(&[S::K("nope")])), None);
        assert_eq!(w(leaf(&[S::K("nil")])), Value::Null);
        assert_eq!(w(leaf(&[S::K("nope")])), Value::Null);
        assert_eq!(w(leaf(&[S::K("result")]))["count"], Value::from(3));
    }

    /// The path slice is built inline in a single expression (a `&[K(..)]`
    /// literal lives to the end of the enclosing statement). Hoisting it into
    /// a `let` that outlives a temporary key would be E0716 — this test is the
    /// compile-time proof that the inline form is fine, including a `String`
    /// key borrowed for the slice.
    #[test]
    fn path_slice_accepts_a_borrowed_runtime_key() {
        let v = sample();
        let key: String = "freezeStatus".to_string();
        assert_eq!(
            u(g(&v, &[S::K("result"), S::K(&key)])).as_deref(),
            Some("frozen")
        );
        // And a `&String` coerces to `&str` at the variant constructor.
        let key_ref: &String = &key;
        assert!(g(&v, &[S::K("result"), S::K(key_ref)]).is_some());
    }

    #[test]
    fn null_leaf_is_present_but_absent_is_missing() {
        // The distinction the old chains relied on: `Some(Null)` vs `None`.
        let v = sample();
        assert_eq!(j(v.get("nil")), Some(Value::Null));
        assert_eq!(j(v.get("nope")), None);
        assert_eq!(w(v.get("nil")), Value::Null);
    }

    #[test]
    fn o_matches_the_json_macro_it_replaced() {
        // The emitter swapped `serde_json::json!({...})` for `o([...])`; the
        // two must build byte-identical Values. `Map` is a `BTreeMap` here
        // (no `preserve_order`), so key order is sorted either way — the
        // pairing, not the ordering, is what the emitter has to preserve.
        assert_eq!(o([]), serde_json::json!({}));
        assert_eq!(
            o([
                ("s", Value::from("x")),
                ("n", Value::from(3)),
                ("b", Value::from(true)),
                ("z", Value::Null),
            ]),
            serde_json::json!({"s": "x", "n": 3, "b": true, "z": null})
        );

        // A duplicate key keeps the LAST value, like JS object-literal
        // evaluation left to right.
        assert_eq!(
            o([("b", Value::from(1)), ("b", Value::from(2))])["b"],
            serde_json::json!(2)
        );
    }
}
