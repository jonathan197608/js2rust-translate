//! Shared render plumbing: JSON field readers, markdown cells, function spans, problem-line extraction and type-to-JSDoc text. Pure move out of `sv_typing.rs` (Q1b-4); behaviour frozen.

/// One row of the repair ticket: a single corpus location plus every defect
/// view that landed on it (a value conflict and a JSDoc mismatch can share
/// a function).
pub(crate) struct TicketItem {
    pub(crate) label: &'static str,
    pub(crate) file: String,
    pub(crate) line: u64,
    pub(crate) fn_name: String,
    pub(crate) detail: String,
    pub(crate) members: Vec<String>,
    /// JS names behind the slots (`order.是否测试环境`); a foreign key, not a
    /// label, so a field conflict can be grepped across the file.
    pub(crate) names: Vec<String>,
    pub(crate) evidence: Vec<String>,
}

pub(crate) fn jstring(v: &serde_json::Value, key: &str) -> String {
    v.get(key)
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string()
}

/// The struct name behind an `Obj(…)` type display, unwrapping Option/Vec
/// wrappers — used to look up an inferred shape's member set for the
/// N7 globals report.
pub(crate) fn inner_obj_name(t: &crate::infer::typing::Ty) -> Option<&str> {
    match t {
        crate::infer::typing::Ty::Obj(n) => Some(n),
        crate::infer::typing::Ty::Opt(inner) | crate::infer::typing::Ty::Array(inner) => {
            inner_obj_name(inner)
        }
        _ => None,
    }
}

pub(crate) fn jstrings(v: &serde_json::Value, key: &str) -> Vec<String> {
    v.get(key)
        .and_then(|x| x.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn md_cell(s: &str) -> String {
    s.replace('|', "\\|")
}

/// 1-based inclusive line range of the function starting at `line`.
///
/// Ends where the brace opened on the declaration line closes. Brace counting
/// is deliberately crude: a `{` inside a string only makes the range a little
/// longer, never wrong.
pub(crate) fn function_span(
    corpus: &std::path::Path,
    file: &str,
    line: u64,
) -> Option<(usize, usize)> {
    if file.is_empty() || line == 0 {
        return None;
    }
    let text = std::fs::read_to_string(corpus.join(file)).ok()?;
    let lines: Vec<&str> = text.lines().collect();
    let start = (line as usize).saturating_sub(1);
    if start >= lines.len() {
        return None;
    }
    let mut depth = 0i32;
    let mut opened = false;
    for (i, text_line) in lines.iter().enumerate().skip(start) {
        for c in text_line.chars() {
            match c {
                '{' => {
                    depth += 1;
                    opened = true;
                }
                '}' => depth -= 1,
                _ => {}
            }
        }
        if opened && depth <= 0 {
            return Some((start + 1, i + 1));
        }
    }
    // No closing brace (truncated file): cap the range.
    Some((start + 1, lines.len().min(start + 60)))
}

/// Prefer the JS name (`getMobileParam`) over the module key
/// (`routes_130_get_mobile_param`): the ticket is read by corpus authors.
pub(crate) fn display_fn(v: &serde_json::Value) -> String {
    let n = jstring(v, "js_name");
    if !n.is_empty() {
        return n;
    }
    let owners = jstrings(v, "owners");
    if !owners.is_empty() {
        return owners.join(", ");
    }
    jstring(v, "fn")
}

pub(crate) fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        return s.to_string();
    }
    let mut out: String = s.chars().take(n).collect();
    out.push('…');
    out
}

/// The lines a repair item should point at.
///
/// The owner asked for the PROBLEM lines, not the whole body. A conflict's
/// two arms can sit a thousand lines apart, so a struct-field conflict lists
/// every line mentioning the field; a return conflict lists the function's
/// `return` statements; a parameter/local conflict lists the lines mentioning
/// that name. Whatever the set, the function's own declaration line rides
/// first (with its `@returns` doc line when adjacent), so "declares X, never
/// returns" is checkable on the ticket alone. All capped, since a ticket page
/// per item helps nobody.
pub(crate) fn problem_lines(
    corpus: &std::path::Path,
    file: &str,
    line: u64,
    names: &[String],
    members: &[String],
) -> Vec<(usize, String)> {
    let Ok(text) = std::fs::read_to_string(corpus.join(file)) else {
        return Vec::new();
    };
    let all: Vec<(usize, String)> = text
        .lines()
        .enumerate()
        .map(|(i, l)| (i + 1, l.trim().to_string()))
        .collect();

    // ① Struct-field conflict: both arms can sit anywhere in the file.
    if let Some(field) = field_name_of(names) {
        let mut hits: Vec<(usize, String)> = all
            .iter()
            .filter(|(_, l)| l.contains(&field))
            .take(CAP_LINES)
            .cloned()
            .collect();
        prepend_head(&mut hits, &all, line as usize);
        return hits;
    }

    let (lo, hi) = function_span(corpus, file, line).unwrap_or((line as usize, line as usize + 60));
    let role = members
        .first()
        .and_then(|m| m.rsplit_once("::").map(|(_, r)| r.to_string()))
        .unwrap_or_default();
    // ② A return-slot item (conflict or mismatch) is about the `return`
    // statements; a value named `names` otherwise. A mismatch entry carries
    // no members and the ret slot's name IS the fn name, which would match
    // everywhere — so treat a missing needle as a return item too.
    let needles: Vec<&str> = if role == "ret" || names.iter().all(|n| n.is_empty()) {
        vec!["return"]
    } else {
        names
            .iter()
            .map(String::as_str)
            .filter(|n| !n.is_empty())
            .collect()
    };

    let mut hits: Vec<(usize, String)> = all
        .iter()
        .filter(|(n, _)| *n >= lo && *n <= hi)
        .filter(|(_, l)| needles.iter().any(|x| l.contains(x)))
        .take(CAP_LINES)
        .cloned()
        .collect();
    // A no-return mismatch has zero needle hits BY CONSTRUCTION: the
    // declaration head then proves the absence on the ticket.
    prepend_head(&mut hits, &all, line as usize);
    dedup_hits(&mut hits);
    hits
}

/// Put the function's declaration line (and the `@returns` doc line right
/// above it, when present) in front. `decl` is 1-based.
pub(crate) fn prepend_head(hits: &mut Vec<(usize, String)>, all: &[(usize, String)], decl: usize) {
    let decl_idx = decl.saturating_sub(1);
    let Some((_, head)) = all.get(decl_idx) else {
        return;
    };
    if hits.first().is_some_and(|(n, _)| *n == decl) {
        return;
    }
    // Walk up from the declaration: skip `*/` and ` * …` lines, and keep the
    // first `@returns` doc line found within a short window.
    if decl_idx > 0 {
        let mut doc_hit: Option<(usize, String)> = None;
        let mut doc_close: Option<(usize, String)> = None;
        for i in (decl_idx.saturating_sub(6)..decl_idx).rev() {
            if let Some((n, t)) = all.get(i) {
                if t.contains("@returns") {
                    doc_hit = Some((*n, t.clone()));
                    break;
                }
                if t.trim() == "*/" && doc_close.is_none() {
                    doc_close = Some((*n, t.clone()));
                }
            }
        }
        if let Some(d) = doc_hit.or(doc_close) {
            hits.insert(0, d);
        }
    }
    hits.insert(0, (decl, head.clone()));
    hits.truncate(CAP_LINES + 2);
}

pub(crate) fn dedup_hits(hits: &mut Vec<(usize, String)>) {
    let mut seen = std::collections::BTreeSet::new();
    hits.retain(|(n, _)| seen.insert(*n));
}

const CAP_LINES: usize = 12;

/// The field name behind a struct-member slot (`order.是否测试环境` →
/// `是否测试环境`). None for ret/param/local slots, where the name is the
/// function or a variable and grepping it would match everywhere.
pub(crate) fn field_name_of(names: &[String]) -> Option<String> {
    for n in names {
        if let Some((_, field)) = n.rsplit_once('.') {
            if !field.is_empty() {
                return Some(field.to_string());
            }
        }
    }
    None
}

/// Render the corpus repair ticket (Markdown) from `corpus_fixes`.
///
/// FACTS are exact: the file:line of the owning function, every member slot,
/// and both arms of the evidence. ADVICE is a template per defect class — the
/// tool can prove which binding disagrees and where, but not the business
/// contract, so the owner must pick the fix that matches the call sites.
///
/// `unions` carried the audit list of JSDoc-declared unions; R27 moved that
/// list into the ticket itself (the union section, illegal ones only), so the parameter is
/// gone and the JSON key `declared_unions` keeps the full audit.
///
/// `corpus` is the JS corpus root, used to inline the offending source so the
/// ticket can be read without opening the files.
/// Rust-side type → JSDoc spelling. `None` for slots that must not be
/// suggested (⊥ / conflict / polymorphic union) — a draft never invents a type.
pub(crate) fn ty_to_jsdoc(t: &crate::infer::typing::Ty) -> Option<String> {
    use crate::infer::typing::Ty;
    Some(match t {
        Ty::Unknown | Ty::Conflict(_) | Ty::Poly(_) => return None,
        // P3-1c: a typed-value dictionary (Map boundary) has no spelling
        // in the corpus's JSDoc dialect — `{Object}` would erase the value
        // type the lattice knows. A draft never invents a type, so the
        // suggestion stays `None` until the dialect decision lands.
        Ty::Map(_) => return None,
        Ty::I64 | Ty::F64 => "number".into(),
        Ty::Str => "string".into(),
        Ty::Bool => "boolean".into(),
        Ty::Void => "void".into(),
        Ty::Null => "null".into(),
        Ty::Undefined => "undefined".into(),
        Ty::AnyObj | Ty::Obj(_) => "Object".into(),
        Ty::Array(inner) => {
            let s = ty_to_jsdoc(inner)?;
            if matches!(**inner, Ty::Union(_)) {
                format!("({s})[]")
            } else {
                format!("{s}[]")
            }
        }
        Ty::Opt(inner) => format!("{}|null", ty_to_jsdoc(inner)?),
        Ty::Union(arms) => arms
            .iter()
            .filter_map(ty_to_jsdoc)
            .collect::<Vec<_>>()
            .join("|"),
        Ty::Callback(args) => format!(
            "function({})",
            args.iter()
                .map(|a| ty_to_jsdoc(a).unwrap_or_else(|| "...".into()))
                .collect::<Vec<_>>()
                .join(",")
        ),
    })
}

/// True when every evidence item behind a slot is an approximation (a
/// projection guess riding on an unprojected D7 root, R22). Such a slot may be
/// typed for the EMITTER, but asking the corpus owner to freeze that guess in
/// a JSDoc line would turn an inference approximation into a contract.
pub(crate) fn approx_only(s: &crate::infer::typing::Slot) -> bool {
    if s.evidence.is_empty() {
        return s.approx;
    }
    if s.approx_ev.len() == s.evidence.len() {
        s.approx_ev.iter().all(|v| *v)
    } else {
        s.approx
    }
}

#[cfg(test)]
mod jsdoc_tests {
    use super::*;
    use crate::infer::jsdoc_text::*;
    use crate::infer::render::ticket::render_ticket;

    /// A nested object type is ONE arm. Truncating it at the inner brace made
    /// `{msg, result: {…}}` look like two arms and misreported a legal
    /// `boolean | X` sentinel as a variant defect.
    #[test]
    fn returns_type_keeps_nested_braces() {
        let block =
            "/**\n * @returns {Promise<boolean | {msg: string, result: {timeStamp: string}}>}\n */";
        assert_eq!(
            jsdoc_returns(block).as_deref(),
            Some("Promise<boolean | {msg: string, result: {timeStamp: string}}>")
        );
    }

    #[test]
    fn param_type_keeps_nested_braces() {
        let block = "/**\n * @param {Object<string,Array<{id: string}>>} input desc\n */";
        let got = jsdoc_params(block);
        assert_eq!(
            got.get("input").map(String::as_str),
            Some("Object<string,Array<{id: string}>>")
        );
    }

    #[test]
    fn closing_brace_ignores_inner_pairs() {
        assert_eq!(closing_brace("a: {b: 1}}"), Some(9));
        assert_eq!(closing_brace("a: 1"), None);
    }

    /// `[timeout=120]` is JSDoc's optional-parameter form; the binding name is
    /// the part before `=` — a key of `timeout=120` can never match a slot.
    #[test]
    fn optional_param_name_strips_default() {
        let block = "/**\n * @param {number} [timeout=120] wait ms\n */";
        assert_eq!(
            jsdoc_params(block).get("timeout").map(String::as_str),
            Some("number")
        );
    }

    /// The corpus's type-dictionary form: `@typedef Name` (no braces) + a
    /// `@property {T} field` list. Entity.js is the biggest dictionary.
    #[test]
    fn typedef_blocks_parse_fields() {
        let block = "/**\n * @typedef RuleNameEntity\n * @type {object}\n * @property {string} rule_pk\n * @property {array<string>} account_list\n * @property {boolean} ok\n */";
        let (name, props) = jsdoc_typedefs(block).unwrap();
        assert_eq!(name, "RuleNameEntity");
        assert!(
            props
                .iter()
                .any(|(f, t)| f == "rule_pk" && matches!(t, crate::infer::typing::Ty::Str))
        );
        assert!(props.iter().any(|(f, _)| f == "ok"));
        // A block without a name or without readable properties is not a typedef.
        assert!(jsdoc_typedefs("/**\n * @property {string} x\n */").is_none());
        assert!(jsdoc_typedefs("/**\n * @typedef OnlyName\n */").is_none());
    }

    /// Draft spelling: JS-side types, no draft for a type that is not settled.
    #[test]
    fn jsdoc_drafts_spell_js_types() {
        use crate::infer::typing::Ty;
        assert_eq!(ty_to_jsdoc(&Ty::Str).as_deref(), Some("string"));
        assert_eq!(ty_to_jsdoc(&Ty::Bool).as_deref(), Some("boolean"));
        assert_eq!(
            ty_to_jsdoc(&Ty::Opt(Box::new(Ty::I64))).as_deref(),
            Some("number|null")
        );
        assert_eq!(
            ty_to_jsdoc(&Ty::Array(Box::new(Ty::Str))).as_deref(),
            Some("string[]")
        );
        // A union inside an array needs parens to stay one arm.
        assert_eq!(
            ty_to_jsdoc(&Ty::Array(Box::new(Ty::Union(vec![Ty::Str, Ty::Null])))).as_deref(),
            Some("(string|null)[]")
        );
        assert_eq!(
            ty_to_jsdoc(&Ty::Callback(vec![Ty::I64, Ty::Str])).as_deref(),
            Some("function(number,string)")
        );
        // A draft never invents a type.
        assert_eq!(ty_to_jsdoc(&Ty::Unknown), None);
        assert_eq!(ty_to_jsdoc(&Ty::Conflict("x".into())), None);
    }

    #[test]
    fn function_span_stops_at_function_end() {
        let dir = std::env::temp_dir().join("sv_typing_span_test");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("a.js"),
            "// head\nfunction f(x) {\n  return x;\n}\nfunction g() {\n}\n",
        )
        .unwrap();
        // Declaration on line 2, closing brace on line 4 — never line 6.
        assert_eq!(function_span(&dir, "a.js", 2), Some((2, 4)));
        // A missing file is not an error for the caller.
        assert!(function_span(&dir, "nope.js", 2).is_none());
    }

    #[test]
    fn problem_lines_lists_returns_inside_the_function_only() {
        let dir = std::env::temp_dir().join("sv_typing_problem_lines_test");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("a.js"),
            "function f(x) {\n  if (x) return 1;\n  return 'a';\n}\nfunction g() {\n  return 2;\n}\n",
        )
        .unwrap();
        let hits = problem_lines(
            &dir,
            "a.js",
            1,
            &["f".to_string()],
            &["mod_f::ret".to_string()],
        );
        assert_eq!(hits.len(), 3, "{hits:?}");
        // The declaration line rides first.
        assert_eq!(hits[0].0, 1, "{hits:?}");
        assert!(hits.iter().any(|(l, _)| *l == 2));
        assert!(hits.iter().any(|(l, _)| *l == 3));
        // `g`'s return must not leak in.
        assert!(!hits.iter().any(|(l, _)| *l == 6), "{hits:?}");
    }

    /// A no-return mismatch has zero needle hits by construction; the head
    /// (plus its `@returns` doc line) must still be listed, so "declares
    /// Object, never returns" is checkable on the ticket.
    #[test]
    fn problem_lines_shows_head_when_nothing_matches() {
        let dir = std::env::temp_dir().join("sv_typing_problem_lines_head_test");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("a.js"),
            "  * @returns {Promise<Object>}\n */\nasync function g() {\n  await h();\n}\n",
        )
        .unwrap();
        // No members and an empty name: the ret fallback with no matches.
        let hits = problem_lines(&dir, "a.js", 3, &[], &[]);
        assert!(!hits.is_empty(), "{hits:?}");
        assert_eq!(hits[0].0, 3, "{hits:?}");
        // The adjacent `@returns` doc line is included.
        assert!(
            hits.iter().any(|(l, t)| *l == 1 && t.contains("@returns")),
            "{hits:?}"
        );
    }

    #[test]
    fn ticket_renders_locations_and_escapes_pipes() {
        let cf = serde_json::json!({
            "policy": "",
            "param_variants": [],
            "value_conflicts": [{
                // A bare pipe inside the detail must be escaped: it would
                // otherwise split the markdown table cell.
                "detail": "Obj ⊔ String|bool",
                "file": "routes/130.js",
                "line": 265,
                "js_name": "getMobileParam",
                "members": ["routes_130_get_mobile_param::ret"],
                "owners": ["routes_130_get_mobile_param"],
                "evidence": ["String @routes_130_get_mobile_param::getMobileParam"]
            }],
            "jsdoc_mismatch": [],
            "jsdoc_unions": [{
                "kind": "sentinel",
                "legal": false,
                "fn": "js_async_golang",
                "name": "ret",
                "raw": "Promise<Object|boolean>",
                "file": "js/async.js",
                "line": 83,
                "js_name": "golang"
            }],
            "code_sentinels": [],
            "path_conflicts": [{
                "path": "orderData.附件",
                "sites": [
                    {"ty": "string", "fn": "func_a_main", "file": "func/a.js", "line": 9, "js_name": "main"},
                    {"ty": "Object", "fn": "func_b_check", "file": "func/b.js", "line": 21, "js_name": "check"}
                ]
            }]
        });
        // A nonexistent corpus root must not break rendering: the excerpt is
        // simply omitted.
        // R27: a `T|boolean` declaration is a JSDoc SHAPE defect now, so it is
        // LISTED in the union section (with its pipe escaped inside the cell).
        let md = render_ticket(
            &cf,
            &serde_json::json!({"items": []}),
            std::path::Path::new("."),
            "test baseline",
            "",
            0,
        );
        // Location and the JS name, not the module key.
        assert!(md.contains("`routes/130.js`"), "{md}");
        assert!(md.contains("L265 `getMobileParam`"), "{md}");
        // A bare pipe inside the rendered detail is escaped.
        assert!(md.contains("String\\|bool"), "{md}");
        // The cross-function path conflict renders with both sites named.
        assert!(md.contains("跨函数同路径冲突"), "{md}");
        assert!(md.contains("`orderData.附件`"), "{md}");
        assert!(
            md.contains("`string` @`func/a.js:9` `main`")
                && md.contains("`Object` @`func/b.js:21` `check`"),
            "{md}"
        );
        assert!(md.contains("跨函数路径冲突 1"), "{md}");
        // The illegal union is listed as a repair item, not hidden in a count.
        assert!(md.contains("JSDoc 联合不合规"), "{md}");
        assert!(md.contains("`js/async.js:83`"), "{md}");
        assert!(md.contains("Promise<Object\\|boolean>"), "{md}");
    }
}
