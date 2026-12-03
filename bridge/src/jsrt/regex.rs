//! `RegExp` and the regex-flavoured `String` methods.
//!
//! The translator lowers `re.test(s)`, `s.match(re)`, `s.replace(re, x)` and
//! `s.split(re)` here. Every function compiles the pattern on call: the corpus
//! never reuses a compiled `RegExp` object across calls in a way that would
//! justify a cache, and an invalid pattern must degrade (JS throws at
//! *construction*, which the corpus never relies on) rather than poison the
//! caller with an `Err` it cannot thread through an expression.

/// `re.test(s)` — `false` for an invalid pattern.
/// ES: 22.2.6.16 RegExp.prototype.test ( string ) [+ 22.2.7.2 RegExpBuiltinExec]
/// divergence: pattern compiled per call on the rust `regex` engine — an
/// ECMAScript-syntax SUBSET (no backrefs/lookbehind); invalid pattern →
/// `false` instead of the SyntaxError ES raises at construction.
pub fn test(s: &str, pattern: &str) -> bool {
    regex::Regex::new(pattern)
        .map(|re| re.is_match(s))
        .unwrap_or(false)
}

/// `s.match(re)` as a JSON array of captures, or `None` when it does not match.
///
/// Index 0 is the whole match, the rest are the groups; a group that did not
/// participate is `null` (JS uses `undefined`, which serialises the same way
/// once it reaches JSON).
/// ES: 22.2.6.2 RegExp.prototype.exec ( string ) [match-array shape] +
/// 22.2.7.2 RegExpBuiltinExec ( regexp, string )
pub fn captures(s: &str, pattern: &str) -> Option<serde_json::Value> {
    let re = regex::Regex::new(pattern).ok()?;
    let caps = re.captures(s)?;
    let arr: Vec<serde_json::Value> = caps
        .iter()
        .map(|m| match m {
            Some(m) => serde_json::Value::String(m.as_str().to_string()),
            None => serde_json::Value::Null,
        })
        .collect();
    Some(serde_json::Value::Array(arr))
}

/// `s.replace(re, replacement)` — **all** matches, not just the first.
///
/// The corpus reaches this through `String.prototype.replace` with a regex
/// argument, where every site passes a global pattern (`/x/g`); the translator
/// does not carry the `g` flag, so replacing all is the closer approximation.
/// ES: 22.1.3.19 String.prototype.replace ( searchValue, replaceValue ) +
/// 22.2.6.11 RegExp.prototype [ %Symbol.replace% ] ( string, replaceValue )
/// divergence: replaces ALL matches unconditionally (ES honours the `g`
/// flag); `$1`/`${1}` substitutions rely on the rust replacement syntax.
pub fn replace(s: &str, pattern: &str, replacement: &str) -> String {
    match regex::Regex::new(pattern) {
        Ok(re) => re.replace_all(s, replacement).to_string(),
        Err(_) => s.to_string(),
    }
}

/// `s.split(re)` — a pattern that fails to compile yields the whole string.
/// ES: 22.1.3.23 String.prototype.split ( separator, substringLimit ) +
/// 22.2.6.14 RegExp.prototype [ %Symbol.split% ] ( string, substringLimit )
/// divergence: capture groups are NOT interleaved into the result (ES
/// includes them); invalid pattern → the whole string as one segment.
pub fn split(s: &str, pattern: &str) -> Vec<String> {
    match regex::Regex::new(pattern) {
        Ok(re) => re.split(s).map(|p| p.to_string()).collect(),
        Err(_) => vec![s.to_string()],
    }
}

/// Byte offset of the `ci`-th char; `s.len()` when `ci == char count` (the
/// end position is a valid resume point for `find_at`-style searches).
fn char_index_to_byte(s: &str, ci: usize) -> Option<usize> {
    s.char_indices()
        .nth(ci)
        .map(|(b, _)| b)
        .or_else(|| (ci == s.chars().count()).then_some(s.len()))
}

/// `re.exec(s)` for a **global** regex — the stateful scan primitive the
/// corpus's HTML rewriter (routes/118 `extractSpans`) drives with explicit
/// `lastIndex` reads/writes.
///
/// `last_index` is a **char** index (the same unit `String.substring` uses
/// after translation, chars() slicing): the state machine mixes `match.index`
/// with `substring` bounds, so every index crossing the boundary must be one
/// unit. Byte offsets inside this function are an implementation detail.
///
/// Returns `[whole, g1, .., index, lastIndex]`: the JS match array with two
/// trailing integer slots — `index` (JS `match.index`, char units) and
/// `lastIndex` (the regex's next resume point, char units). A zero-width
/// match advances by one char (the ES2015+ advance), which cannot loop.
/// An invalid pattern or an out-of-range `last_index` yields `None`.
/// ES: 22.2.6.2 RegExp.prototype.exec ( string ) + 22.2.7.2 RegExpBuiltinExec
/// shape: global-scan primitive driven by an explicit char-unit `last_index`
/// (corpus routes/118 `extractSpans`); zero-width advance is the ES2015+
/// behaviour so the scan cannot stick.
pub fn exec(s: &str, pattern: &str, last_index: i64) -> Option<serde_json::Value> {
    let re = regex::Regex::new(pattern).ok()?;
    if last_index < 0 {
        return None;
    }
    let start_byte = char_index_to_byte(s, last_index as usize)?;
    let caps = re.captures_at(s, start_byte)?;
    let whole = caps.get(0)?;
    let start_ci = s[..whole.start()].chars().count();
    let mut end_ci = s[..whole.end()].chars().count();
    if whole.start() == whole.end() {
        end_ci += 1; // zero-width: advance one char so the scan cannot stick
    }
    let mut arr: Vec<serde_json::Value> = caps
        .iter()
        .map(|m| match m {
            Some(m) => serde_json::Value::String(m.as_str().to_string()),
            None => serde_json::Value::Null,
        })
        .collect();
    arr.push(serde_json::Value::from(start_ci as i64));
    arr.push(serde_json::Value::from(end_ci as i64));
    Some(serde_json::Value::Array(arr))
}

/// `s.match(/re/g)` — the **global** match form: every whole match, no
/// capture groups, `None` (JS `null`) when nothing matches. The translator
/// picks this over [`captures`] when the pattern's `g` flag is known (a
/// literal argument or a `g`-flagged literal binding).
/// ES: 22.1.3.14 String.prototype.matchAll ( regexpOrPattern ) — the
/// global form of 22.1.3.13 String.prototype.match: whole matches only.
pub fn match_all(s: &str, pattern: &str) -> Option<serde_json::Value> {
    let re = regex::Regex::new(pattern).ok()?;
    let out: Vec<serde_json::Value> = re
        .captures_iter(s)
        .filter_map(|c| {
            c.get(0)
                .map(|m| serde_json::Value::String(m.as_str().to_string()))
        })
        .collect();
    if out.is_empty() {
        None
    } else {
        Some(serde_json::Value::Array(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_matches_like_regex_test() {
        assert!(test("13800138000", r"^1[0-9]{10}$"));
        assert!(!test("23800138000", r"^1[0-9]{10}$"));
        // An invalid pattern is a non-match, not a panic.
        assert!(!test("anything", r"^(unclosed"));
    }

    #[test]
    fn captures_returns_the_whole_match_and_its_groups() {
        let caps = captures("order-12345-x", r"order-(\d+)-(\w+)").expect("matches");
        assert_eq!(caps, serde_json::json!(["order-12345-x", "12345", "x"]));
        assert_eq!(captures("nope", r"order-(\d+)"), None);
    }

    #[test]
    fn captures_keeps_a_null_slot_for_an_absent_group() {
        // Alternation: the second group never participates on this input.
        let caps = captures("a", r"(a)|(b)").expect("matches");
        assert_eq!(caps, serde_json::json!(["a", "a", null]));
    }

    #[test]
    fn replace_substitutes_every_match() {
        assert_eq!(replace("a1b2c3", r"\d", "#"), "a#b#c#");
        assert_eq!(replace("no digits", r"\d", "#"), "no digits");
        // Invalid pattern: unchanged.
        assert_eq!(replace("a1", r"(", "#"), "a1");
    }

    #[test]
    fn split_breaks_on_every_match() {
        assert_eq!(split("a1b22c", r"\d+"), vec!["a", "b", "c"]);
        assert_eq!(split("plain", r"\d+"), vec!["plain"]);
        assert_eq!(split("a1b", r"("), vec!["a1b"]);
    }

    #[test]
    fn exec_scans_by_char_index_with_state_slots() {
        // Char indices: the multibyte text must not shift them. The state
        // slots trail the array: [-2] = index, [-1] = lastIndex.
        let s = "a<span>x</span>中文<span>y</span>";
        let m1 = exec(s, r"<span[^>]*>", 0).expect("first match");
        let n1 = m1.as_array().unwrap().len();
        assert_eq!(m1[0], serde_json::json!("<span>"));
        assert_eq!(m1[n1 - 2], serde_json::json!(1)); // index
        assert_eq!(m1[n1 - 1], serde_json::json!(7)); // lastIndex (chars)
                                                      // Resume from the previous lastIndex.
        let m2 = exec(s, r"<span[^>]*>", m1[n1 - 1].as_i64().unwrap()).expect("second match");
        let n2 = m2.as_array().unwrap().len();
        assert_eq!(m2[0], serde_json::json!("<span>"));
        assert_eq!(m2[n2 - 2], serde_json::json!(17));
        // Exhaustion: resuming past the last match is None.
        assert_eq!(exec(s, r"<span[^>]*>", m2[n2 - 1].as_i64().unwrap()), None);
        assert_eq!(exec(s, r"<span[^>]*>", -1), None);
    }

    #[test]
    fn exec_keeps_capture_groups_before_the_state_slots() {
        let m = exec("ab12cd", r"(\d+)", 0).expect("matches");
        let n = m.as_array().unwrap().len();
        assert_eq!(m[0], serde_json::json!("12"));
        assert_eq!(m[1], serde_json::json!("12")); // group 1
        assert_eq!(m[n - 2], serde_json::json!(2)); // index
        assert_eq!(m[n - 1], serde_json::json!(4)); // lastIndex
    }

    #[test]
    fn exec_zero_width_advances_one_char() {
        let m = exec("aab", r"b*", 0).expect("matches (zero-width at 0)");
        let n = m.as_array().unwrap().len();
        assert_eq!(m[0], serde_json::json!(""));
        assert_eq!(m[n - 2], serde_json::json!(0)); // index
        assert_eq!(m[n - 1], serde_json::json!(1)); // advanced past the empty match
    }

    #[test]
    fn match_all_returns_every_whole_match_or_none() {
        let s = "<span>a</span><span>b</span>";
        let all = match_all(s, r"</?span[^>]*>").expect("matches");
        assert_eq!(
            all,
            serde_json::json!(["<span>", "</span>", "<span>", "</span>"])
        );
        assert_eq!(match_all("plain", r"</?span[^>]*>"), None);
        // Invalid pattern: no match, not a panic.
        assert_eq!(match_all("x", r"("), None);
    }
}
