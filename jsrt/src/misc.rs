//! Small JavaScript builtins that are pure functions of their arguments.
//!
//! These used to sit on the generated `Host` trait, which forced every product
//! to re-implement them — even though none of them touches I/O. They are
//! deterministic given the same input, so they belong here with `Date` and
//! `RegExp`:
//!
//! - `code_is_8_digits` — the corpus's order-code shape check.
//! - `gen_verify_code` — `Math.floor(100000 + Math.random() * 900000)`.
//! - `random_f64` — `Math.random()`, kept as `random_f64` in the Rust tier.
//!
//! # Why the two random ones are not deterministic
//!
//! `Math.random()` is a *language* builtin whose result is unspecified by
//! ECMAScript; a caller that needs reproducible output supplies its own
//! `Host::random_f64`. That is what `js2rust.toml` does — only projects that
//! do not care about reproducibility take the `jsrt` copy. The signature and
//! range (`[0, 1)`) are the part that is fixed here.
//!
//! # Why no `uuid`
//!
//! `uuid()` reads a random source and produces a formatted identifier; both
//! the source and the alphabet are product policy (the corpus uses whatever
//! the runtime handed it), so it stays a `Host` fn.

/// `genVerifyCode()` — `Math.floor(100000 + Math.random() * 900000)`.
///
/// Zero-arity on purpose: the JS takes no arguments, and the translator emits
/// `js2rust_bridge::jsrt::<path>(args..)` straight from the config's arg list,
/// so a parameter here would mean rewriting every call site. The draw comes
/// from [`random_f64`], which keeps this out of the `Host` trait.
/// ES: composite 21.3.2.16 Math.floor + 21.3.2.28 Math.random (project fn)
pub fn gen_verify_code() -> i64 {
    100_000 + (random_f64() * 900_000.0).floor() as i64
}

/// `isPreview` — the deployment-policy flag, answered without I/O.
///
/// The bridge cannot know which environment it is running in, so the default
/// is `false` (production). A project that needs the Rust tier to see a real
/// value points its `[runtime_globals]` entry at an expression of its own —
/// that is config, not a `Host` method.
/// ES: none (project deployment policy; not an ECMA-262 semantic).
pub fn is_preview() -> bool {
    false
}

/// Whether `code` is exactly eight ASCII decimal digits (`isValidCode`).
///
/// The name spells the rule out instead of taking a length parameter: the
/// translator emits `js2rust_bridge::jsrt::<path>(args..)` straight from the
/// config's arg list, so an extra parameter would have to be threaded through
/// every call site for no gain.
/// ES: none (project shape check — the corpus's order-code format).
pub fn code_is_8_digits(code: &str) -> bool {
    code.len() == 8 && code.bytes().all(|b| b.is_ascii_digit())
}

/// JS WhiteSpace ∪ LineTerminator (ES TrimString white-space set: 11.2.2
/// White Space + 11.3 Line Terminators — U+0009, U+000B, U+000C, U+0020,
/// U+00A0, U+FEFF, U+1680, U+2000–200A, U+2028, U+2029, U+202F, U+205F,
/// U+3000). Deliberately NOT Rust's `char::is_whitespace`: U+0085 is
/// whitespace to Rust but is not JS WhiteSpace, and U+FEFF (BOM) is JS
/// WhiteSpace but not Rust whitespace.
fn is_js_trim(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n'
            | '\x0b'
            | '\x0c'
            | '\r'
            | ' '
            | '\u{00a0}'
            | '\u{feff}'
            | '\u{1680}'
            | '\u{2000}'
            ..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
    )
}

/// `s.trim()` — ES 22.1.3.32 over the TrimString set.
///
/// `str::trim` is close but not equal: it leaves U+FEFF (a BOM at the start
/// of imported text survives Rust's trim, JS strips it) and trims U+0085
/// (JS keeps it). Both directions are pinned by matrix rows.
/// ES: 22.1.3.32 String.prototype.trim
pub fn js_trim(s: &str) -> String {
    s.trim_matches(is_js_trim).to_string()
}

/// `s.indexOf(needle)` — ES 22.1.3.9, result in UTF-16 code units.
///
/// `str::find` yields a BYTE offset: on CJK text the two differ (1 CJK char
/// is 3 UTF-8 bytes, 1 UTF-16 unit), and the corpus feeds the result back to
/// `substring` (its char-based model), e.g.
/// `processedExample.substring(processedExample.indexOf("】") + 1)` — the
/// byte/char mismatch slices the wrong tail. Counting the chars before the
/// byte position is exact for all BMP text (the whole corpus); an astral
/// char counts 1 here vs 2 UTF-16 units in JS (registered divergence).
/// -1 when absent; the empty needle yields 0.
/// ES: 22.1.3.9 String.prototype.indexOf
pub fn index_of_units(hay: &str, needle: &str) -> i64 {
    hay.find(needle)
        .map(|i| hay[..i].chars().count() as i64)
        .unwrap_or(-1)
}

/// `s.lastIndexOf(needle)` — ES 22.1.3.11, last occurrence in UTF-16 code
/// units. Same byte→char conversion and the same BMP-exact / astral
/// divergence note as [`index_of_units`]; the corpus reads a file path's
/// last `.` or `/` and slices with the result.
/// ES: 22.1.3.11 String.prototype.lastIndexOf
pub fn last_index_of_units(hay: &str, needle: &str) -> i64 {
    hay.rfind(needle)
        .map(|i| hay[..i].chars().count() as i64)
        .unwrap_or(-1)
}

/// `parseInt(string [, radix])` — ES 19.2.4 for radix 10 and the
/// undefined (auto-detect) radix. The translator only emits those two inputs
/// (any other radix is rejected at translation time); `radix: 0` here means
/// "call had no radix", which auto-detects `0x`/`0X` to hexadecimal.
///
/// Semantics pinned against the spec (previously the inline
/// `.parse::<i64>().unwrap_or(0)` lost both the prefix-parse and the NaN):
/// - TrimString first (JS WhiteSpace + LineTerminator set, NOT Rust's wider
///   `char::is_whitespace` — e.g. U+0085 is whitespace to Rust, not to JS).
/// - Optional `+`/`-` sign; `radix 0` + `0x`/`0X` prefix → radix 16 with the
///   prefix stripped (radix 10 keeps it, so `parseInt("0x10", 10)` is 0).
/// - Parses the LONGEST PREFIX of radix digits — trailing junk is ignored
///   (`parseInt("12abc")` is 12), and no digits at all is NaN
///   (`parseInt("abc")`, `parseInt("")`, `parseInt("-")`).
/// - Returns f64 so NaN reaches `isNaN`/arithmetic like the JS Number.
///   Values stay far below 2^53 for every corpus input (digits, counts,
///   id-card fragments), so the f64 is exact.
/// - Generic over the input: the translator hands over whatever the coerced
///   call argument evaluates to, wrapped in a LOAD-BEARING BORROW `&(..)`
///   (`&str` views and `String` expressions alike — a bare String binding
///   would move and break later uses in the same statement).
///
/// ES: 19.2.4 parseInt ( string, radix ) (legacy ES5 15.1.2.2)
pub fn parse_int<S: AsRef<str>>(s: S, radix: u32) -> f64 {
    fn run(s: &str, radix: u32) -> f64 {
        let t = s.trim_matches(is_js_trim);
        let (neg, t) = match t.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, t.strip_prefix('+').unwrap_or(t)),
        };
        let mut radix = radix;
        let mut t = t;
        if radix == 0 {
            if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                radix = 16;
                t = hex;
            } else {
                radix = 10;
            }
        } else if radix == 16 {
            t = t
                .strip_prefix("0x")
                .or_else(|| t.strip_prefix("0X"))
                .unwrap_or(t);
        }
        let digit = |c: char| c.to_digit(radix.clamp(2, 36));
        let mut value: f64 = 0.0;
        let mut seen = false;
        for c in t.chars() {
            match digit(c) {
                Some(d) => {
                    seen = true;
                    value = value * f64::from(radix) + f64::from(d);
                }
                None => break,
            }
        }
        if !seen {
            return f64::NAN;
        }
        if neg { -value } else { value }
    }
    run(s.as_ref(), radix)
}

/// `parseFloat(string)` — ES 19.2.5: TrimString, optional sign, then the
/// LONGEST PREFIX forming a decimal literal (digits, one `.`, optional
/// exponent, or `Infinity`). Trailing junk is ignored (`parseFloat("1.5元")`
/// is 1.5); nothing parseable is NaN.
///
/// The old inline emission `.parse::<f64>().unwrap_or(f64::NAN)` (N32) fixed
/// the NaN sentinel but kept the whole-string requirement — a prefixed or
/// padded value folded to NaN. This helper completes it, mirroring
/// [`parse_int`]'s shape.
///
/// ES: 19.2.5 parseFloat ( string ) (legacy ES5 15.1.2.3)
pub fn parse_float<S: AsRef<str>>(s: S) -> f64 {
    fn run(s: &str) -> f64 {
        let t = s.trim_matches(is_js_trim);
        let (neg, t) = match t.strip_prefix('-') {
            Some(r) => (true, r),
            None => (false, t.strip_prefix('+').unwrap_or(t)),
        };
        // Longest decimal-literal prefix: [0-9]* .? [0-9]* ([eE][+-]?[0-9]+)?
        // — at least one digit must be present in the mantissa.
        let bytes = t.as_bytes();
        let mut i = 0;
        let mut digits = 0;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
        if i < bytes.len() && bytes[i] == b'.' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
                digits += 1;
            }
        }
        if digits == 0 {
            // "Infinity" (with the sign already split) — or nothing at all.
            if t == "Infinity" {
                return if neg {
                    f64::NEG_INFINITY
                } else {
                    f64::INFINITY
                };
            }
            return f64::NAN;
        }
        if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
            let save = i;
            i += 1;
            if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
                i += 1;
            }
            let mut exp_digits = 0;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
                exp_digits += 1;
            }
            if exp_digits == 0 {
                i = save; // trailing 'e' without digits is junk, not part of the literal
            }
        }
        let v: f64 = t[..i].parse().unwrap_or(f64::NAN);
        if neg { -v } else { v }
    }
    run(s.as_ref())
}

/// `Math.random()` — a value in `[0, 1)`.
/// ES: 21.3.2.28 Math.random ( ) — range [0,1) is the spec'd contract;
/// the draw itself is unspecified by ECMA-262 and stays a project concern.
///
/// Uses a xorshift-style step over the thread-local state so concurrent
/// callers do not serialize on a global lock. Quality is irrelevant: the
/// corpus only uses it for jitter and for verify codes.
pub fn random_f64() -> f64 {
    use std::cell::Cell;
    thread_local! {
        // Seeded from the address of a stack local plus the thread id, i.e.
        // from values the OS gives each thread separately. No clock, no
        // environment: nothing here reads process-wide state.
        static STATE: Cell<u64> = Cell::new(seed());
    }
    fn seed() -> u64 {
        let marker = 0u8;
        let addr = std::ptr::addr_of!(marker) as u64;
        let tid = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            std::thread::current().id().hash(&mut h);
            h.finish()
        };
        // Mix so that neighbouring addresses do not give correlated streams.
        let mut s = addr ^ tid.rotate_left(17) ^ 0x9E37_79B9_7F4A_7C15;
        s ^= s >> 30;
        s = s.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        s ^= s >> 27;
        s = s.wrapping_mul(0x94D0_49BB_1331_11EB);
        s ^ (s >> 31) | 1
    }
    STATE.with(|cell| {
        let mut x = cell.get();
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        cell.set(x);
        // 53 significant bits -> [0, 1), same precision as double.
        ((x >> 11) as f64) * (1.0 / (1u64 << 53) as f64)
    })
}

/// `getDefaultAIWaitTime()` — `DAY_MS + Math.floor(Math.random() * 7 * HOUR_MS)`.
///
/// The corpus's default wait before an AI follow-up query: one day of jitter
/// space over the base day. Pure arithmetic over [`random_f64`], so it shares
/// the same contract — a project needing reproducible draws overrides the
/// draw, not this function.
/// ES: composite 21.3.2.16 Math.floor + 21.3.2.28 Math.random (project fn)
pub fn default_ai_wait_time() -> i64 {
    const DAY_MS: i64 = 86_400_000;
    const HOUR_MS: i64 = 3_600_000;
    DAY_MS + (random_f64() * 7.0 * HOUR_MS as f64).floor() as i64
}

/// `TemplateFunc.stringify` runtime equivalent (`js_template_stringify`).
///
/// Recursively rewrites every string leaf into its JSON-escaped body — WITHOUT
/// the surrounding quotes — leaving non-string leaves verbatim. Used by the
/// template-string lowering when an interpolation lands inside a GraphQL
/// fragment body: the raw JS string content and the escaped form are
/// indistinguishable to the GraphQL parser for the corpus's value shapes.
///
/// Pure structural recursion (no I/O, no host state), so it lives in `jsrt`
/// instead of the generated `Host` trait or a project-owned handwritten file.
/// ES: variant of 25.5.4.3 QuoteJSONString ( value ) — the escape table is
/// the spec's, minus the surrounding quotes (project shape for GraphQL
/// fragment interpolation).
/// JS relational comparison where the JSON side may be a numeric string:
/// `"3" > 0` parses; unparseable/missing behaves like NaN -> false. Used by
/// the translator for `<json> <op> <number>` conditions so the value is
/// evaluated once WITHOUT a block in the `if` condition (clippy
/// blocks_in_conditions) -- routes/create_order `sumAgentFee > 0`.
pub fn num_cmp(value: &serde_json::Value, op: &str, rhs: f64) -> bool {
    let lhs = value
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| value.as_f64());
    let Some(l) = lhs else { return false };
    match op {
        ">" => l > rhs,
        ">=" => l >= rhs,
        "<" => l < rhs,
        "<=" => l <= rhs,
        "==" => l == rhs,
        "!=" => l != rhs,
        _ => false,
    }
}

/// N46: JS `<`/`>` between two JSON values — JS compares as STRINGS when
/// both primitives are strings, else numerically (ToNumber; NaN -> false).
/// Single-call expression so `if` conditions stay block-free (clippy
/// blocks_in_conditions, remind_task `currentTime < futureTimeInt`).
pub fn json_cmp(l: &serde_json::Value, op: &str, r: &serde_json::Value) -> bool {
    let to_num = |v: &serde_json::Value| {
        v.as_str()
            .and_then(|s| s.parse::<f64>().ok())
            .or_else(|| v.as_f64())
    };
    if let (Some(a), Some(b)) = (l.as_str(), r.as_str()) {
        return match op {
            "<" => a < b,
            "<=" => a <= b,
            ">" => a > b,
            ">=" => a >= b,
            "==" => a == b,
            "!=" => a != b,
            _ => false,
        };
    }
    match (to_num(l), to_num(r)) {
        (Some(a), Some(b)) => match op {
            "<" => a < b,
            "<=" => a <= b,
            ">" => a > b,
            ">=" => a >= b,
            "==" => a == b,
            "!=" => a != b,
            _ => false,
        },
        _ => false,
    }
}

/// N46: JS relational comparison of a JSON value against a STRING operand:
/// the JSON side may hold a string (lexicographic) or a number (numeric
/// against the parsed string; NaN -> false). Single-call expression for
/// block-free `if` conditions (remind_task `aiRemindCount <
/// maxAiRemindCount`).
pub fn json_str_cmp(l: &serde_json::Value, op: &str, r: &str) -> bool {
    if let Some(s) = l.as_str() {
        return match op {
            "<" => s < r,
            "<=" => s <= r,
            ">" => s > r,
            ">=" => s >= r,
            "==" => s == r,
            "!=" => s != r,
            _ => false,
        };
    }
    let lhs = l
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| l.as_f64());
    let rhs = r.parse::<f64>().ok();
    match (lhs, rhs) {
        (Some(a), Some(b)) => match op {
            "<" => a < b,
            "<=" => a <= b,
            ">" => a > b,
            ">=" => a >= b,
            "==" => a == b,
            "!=" => a != b,
            _ => false,
        },
        _ => false,
    }
}

pub fn js_template_stringify(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::String(s) => serde_json::Value::String(json_escape_body(s)),
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(js_template_stringify).collect())
        }
        serde_json::Value::Object(map) => serde_json::Value::Object(
            map.iter()
                .map(|(k, v)| (k.clone(), js_template_stringify(v)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// `xs.flat()` — Array.prototype.flat with the omitted-argument depth (1):
/// each ARRAY element splices its contents in one level, every non-array
/// element passes through verbatim (holes read as null and survive as null
/// elements — no elision, matching the engine behaviour over JSON values).
///
/// Depth-1 only: the translator rejects `flat(n)` at the call site, so no
/// deeper recursion exists to name. Lenient per the crate rule: a non-array
/// receiver (JS would throw TypeError) collapses to the empty array —
/// every translated call site guards the receiver with `|| []` first, so
/// the branch reads "absent list flattens to empty", the natural corpus
/// meaning.
/// ES: 23.1.3.13 Array.prototype.flat ( [ depth ] ) — depth 1 only (the
/// omitted-argument default the corpus shapes use); the clause number is
/// anchored to flatMap's 23.1.3.14 (adjacent properties, flat listed first).
pub fn flat(v: &serde_json::Value) -> serde_json::Value {
    let Some(items) = v.as_array() else {
        return serde_json::Value::Array(Vec::new());
    };
    let mut out: Vec<serde_json::Value> = Vec::with_capacity(items.len());
    for el in items {
        match el.as_array() {
            Some(inner) => out.extend(inner.iter().cloned()),
            None => out.push(el.clone()),
        }
    }
    serde_json::Value::Array(out)
}

/// JSON-escape a string body WITHOUT the surrounding quotes (`"` -> `\"`,
/// `\` -> `\\`, the five short control escapes, everything else verbatim).
/// Kept char-for-char identical to the handwritten corpus twin it replaces.
fn json_escape_body(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verify_code_is_six_digits() {
        for _ in 0..64 {
            let code = gen_verify_code();
            assert!((100_000..1_000_000).contains(&code), "{code}");
        }
    }

    #[test]
    fn valid_code_checks_length_and_digits() {
        assert!(code_is_8_digits("12345678"));
        assert!(!code_is_8_digits("1234567"), "too short");
        assert!(!code_is_8_digits("123456789"), "too long");
        assert!(!code_is_8_digits("1234567x"), "non-digit");
        assert!(!code_is_8_digits(""));
    }

    #[test]
    fn random_is_in_unit_interval_and_varies() {
        let a = random_f64();
        let b = random_f64();
        assert!((0.0..1.0).contains(&a), "{a}");
        assert!((0.0..1.0).contains(&b), "{b}");
        assert_ne!(a, b, "two draws must differ");
    }

    #[test]
    fn ai_wait_time_is_day_plus_up_to_seven_hours() {
        for _ in 0..64 {
            let ms = default_ai_wait_time();
            assert!(
                (86_400_000..86_400_000 + 7 * 3_600_000).contains(&ms),
                "{ms}"
            );
        }
    }

    #[test]
    fn template_stringify_escapes_string_leaves_only() {
        use serde_json::json;
        // A string leaf becomes the escaped body (no quotes).
        assert_eq!(
            js_template_stringify(&json!("a\"b\\c")),
            json!("a\\\"b\\\\c")
        );
        // Nested strings inside arrays/objects are rewritten in place; other
        // leaves pass through verbatim.
        let input = json!({"k": ["x\ny", 12, true, null]});
        let out = js_template_stringify(&input);
        assert_eq!(out["k"][0], json!("x\\ny"));
        assert_eq!(out["k"][1], json!(12));
        assert_eq!(out["k"][2], json!(true));
        assert_eq!(out["k"][3], json!(null));
    }

    #[test]
    fn flat_splices_one_level_and_keeps_scalars() {
        use serde_json::json;
        // Mixed nest: arrays splice their contents, scalars pass through.
        assert_eq!(
            flat(&json!([[1, 2], "a", [null], [], {"k": 1}])),
            json!([1, 2, "a", null, {"k": 1}])
        );
        // Depth 1 only: the inner [3] survives whole.
        assert_eq!(flat(&json!([[[3]]])), json!([[3]]));
        // Empty list stays empty; absent/non-array receivers collapse the
        // lenient way (every translated site guards with `|| []`).
        assert_eq!(flat(&json!([])), json!([]));
        assert_eq!(flat(&serde_json::Value::Null), json!([]));
        assert_eq!(flat(&json!({"k": 1})), json!([]));
    }
}
