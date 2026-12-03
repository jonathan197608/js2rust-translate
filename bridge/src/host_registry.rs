//! Built-in registry of the bridge's jsrt host functions (M2a).
//!
//! These are ENGINE-level JS builtins (`Date` / `RegExp` semantics and the
//! small `misc` helpers) implemented in `js2rust_bridge::jsrt` - they are
//! mechanism, not project data, so they live here instead of every project's
//! `js2rust.toml`. The schema is exactly `[[host.native_functions]]`; the
//! translator parses this text with the same serde types and merges it with
//! the project's own entries (a project entry whose `rust_name` matches a
//! builtin overrides it - that is the override hook).

/// The registry, as TOML text (parsed by `js2rust::config` with
/// `NativeFnEntry`). Kept as text so the schema has a single definition.
pub const JSRT_HOST_FNS_TOML: &str = r#"
[[native_functions]]
js_name = "isValidCode"
rust_name = "is_valid_code"
layer = "jsrt"
jsrt_path = "misc::code_is_8_digits"
source = "async.js"
args = ["Str"]
ret = "Bool"
doc = [
    "Check if an order code is 8 decimal digits (`isValidCode`).",
    "JS: `isValidCode(code)`. The jsrt copy does the shape check; a",
    "product that accepts other code formats overrides it with its own",
    "`Host` fn instead.",
]
params = ["code"]
decls = true
[[native_functions]]
js_name = "isPreview"
rust_name = "is_preview"
layer = "jsrt"
jsrt_path = "misc::is_preview"
source = "async.js"
args = []
ret = "Bool"
doc = [
    "Is preview environment.",
    "JS: `isPreview`. This is deployment policy: the `jsrt` copy answers",
    "`false`, and the project's `[runtime_globals]` entry may point the",
    "Rust tier at a different expression instead.",
]
decls = true
[[native_functions]]
js_name = ""
rust_name = "random_f64"
layer = "jsrt"
jsrt_path = "misc::random_f64"
source = "sync.js"
args = []
ret = "F64"
doc = ["Generate a random f64 in [0, 1).", "JS: `Math.random()`. The `jsrt` copy is a thread-local xorshift;", "tests that need a fixed draw override it with their own `Host` fn."]
decls = true
[[native_functions]]
js_name = ""
rust_name = "parse_date_ms"
layer = "jsrt"
jsrt_path = "date::parse"
source = "date"
args = ["Str"]
ret = "Num"
doc = ["Parse a date string (ISO/DB timestamp) into epoch ms.", "JS: `new Date(str).getTime()` — invalid input -> 0 (JS gives NaN;", "the corpus never compares NaN downstream)."]
params = ["s"]
decls = true
[[native_functions]]
js_name = ""
rust_name = "date_ymd_ms"
layer = "jsrt"
jsrt_path = "date::from_ymd"
tz_offset_sec = 0
source = "date"
args = ["Num", "Num", "Num", "Num", "Num", "Num"]
ret = "Num"
doc = ["Calendar constructor (JS months are 0-based). JS: `new Date(y, m, d, h, mi, s)`."]
params = ["year", "month", "day", "hour", "minute", "second"]
decls = false
[[native_functions]]
js_name = ""
rust_name = "date_year"
layer = "jsrt"
jsrt_path = "date::year"
tz_offset_sec = 0
source = "date"
args = ["Num"]
ret = "Num"
doc = ["Year component (local time). JS: `d.getFullYear()`."]
params = ["ms"]
decls = true
[[native_functions]]
js_name = ""
rust_name = "date_month"
layer = "jsrt"
jsrt_path = "date::month"
tz_offset_sec = 0
source = "date"
args = ["Num"]
ret = "Num"
doc = ["Month component, 0-based (local time). JS: `d.getMonth()`."]
params = ["ms"]
decls = true
[[native_functions]]
js_name = ""
rust_name = "date_day"
layer = "jsrt"
jsrt_path = "date::day"
tz_offset_sec = 0
source = "date"
args = ["Num"]
ret = "Num"
doc = ["Day-of-month component (local time). JS: `d.getDate()`."]
params = ["ms"]
decls = true
[[native_functions]]
js_name = ""
rust_name = "date_hour"
layer = "jsrt"
jsrt_path = "date::hour"
tz_offset_sec = 0
source = "date"
args = ["Num"]
ret = "Num"
doc = ["Hour component (local time). JS: `d.getHours()`."]
params = ["ms"]
decls = true
[[native_functions]]
js_name = ""
rust_name = "date_minute"
layer = "jsrt"
jsrt_path = "date::minute"
tz_offset_sec = 0
source = "date"
args = ["Num"]
ret = "Num"
doc = ["Minute component (local time). JS: `d.getMinutes()`."]
params = ["ms"]
decls = true
[[native_functions]]
js_name = ""
rust_name = "date_second"
layer = "jsrt"
jsrt_path = "date::second"
tz_offset_sec = 0
source = "date"
args = ["Num"]
ret = "Num"
doc = ["Second component (local time). JS: `d.getSeconds()`."]
params = ["ms"]
decls = true
[[native_functions]]
js_name = ""
rust_name = "date_milli"
layer = "jsrt"
jsrt_path = "date::milli"
source = "date"
args = ["Num"]
ret = "Num"
doc = ["Millisecond component. JS: `d.getMilliseconds()`."]
params = ["ms"]
is_host = false
decls = false
[[native_functions]]
js_name = ""
rust_name = "date_set_hours"
layer = "jsrt"
jsrt_path = "date::set_hours"
tz_offset_sec = 0
source = "date"
args = ["Num", "Num", "Num", "Num", "Num"]
ret = "Num"
doc = ["setHours on the calendar day (local time); returns the shifted", "timestamp. JS: `d.setHours(h, m, s, ms)` returns the new ms."]
params = ["ms", "hour", "minute", "second", "milli"]
is_host = false
decls = true
[[native_functions]]
js_name = ""
rust_name = "date_set_day"
layer = "jsrt"
jsrt_path = "date::set_day"
tz_offset_sec = 0
source = "date"
args = ["Num", "Num"]
ret = "Num"
doc = ["Set the day-of-month (local time); returns the shifted timestamp.", "JS: `d.setDate(n)` returns the new ms."]
params = ["ms", "day"]
is_host = false
decls = true
[[native_functions]]
js_name = ""
rust_name = "date_set_year"
layer = "jsrt"
jsrt_path = "date::set_year"
tz_offset_sec = 0
source = "date"
args = ["Num", "Num"]
ret = "Num"
doc = ["Set the year (local time); returns the shifted timestamp.", "L7: JS `d.setFullYear(y)` returns the new ms (age_16/age_60 birth-date + ageRequired)."]
params = ["ms", "year"]
is_host = false
decls = true
[[native_functions]]
js_name = ""
rust_name = "date_set_month"
layer = "jsrt"
jsrt_path = "date::set_month"
tz_offset_sec = 0
source = "date"
args = ["Num", "Num", "Num"]
ret = "Num"
doc = ["Set the month (0-based, local time); returns the shifted timestamp.", "Optional day arg defaults to 1. JS: `d.setMonth(m[, d])` returns the new ms."]
params = ["ms", "month", "day"]
is_host = false
decls = true
decls_arity = 2
[[native_functions]]
js_name = ""
rust_name = "format_date_ms"
layer = "jsrt"
jsrt_path = "date::format"
tz_offset_sec = 0
source = "date"
args = ["Num", "Str"]
ret = "Str"
doc = ["Format an epoch-ms date with a Java-style pattern", "(`yyyy`, `MM`, `dd`, `HH`, `mm`, `ss`, `SSS`; GMT+8). JS: `getTimeWithFormat(date, fmt)`."]
params = ["ms", "format"]
is_host = false
decls = true
[[native_functions]]
js_name = ""
rust_name = "date_day_of_week"
layer = "jsrt"
jsrt_path = "date::day_of_week"
tz_offset_sec = 0
source = "date"
args = ["Num"]
ret = "Num"
doc = ["Day of week (0=Sunday, local time). JS: `d.getDay()`."]
params = ["ms"]
decls = true
[[native_functions]]
js_name = ""
rust_name = "date_component_get"
layer = "jsrt"
jsrt_path = "date::component_get"
source = "date"
args = ["Num", "Str"]
ret = "Num"
doc = ["JS-named Date component getter dispatch: `date[method]()` with a", "runtime method name. Wall-clock UTC model."]
params = ["ms", "component"]
decls = true
[[native_functions]]
js_name = ""
rust_name = "date_component_set"
layer = "jsrt"
jsrt_path = "date::component_set"
source = "date"
args = ["Num", "Str", "Num"]
ret = "Num"
doc = ["JS-named Date component setter dispatch: `date.set*(v)` family,", "each setter keeping the parts it does not name."]
params = ["ms", "component", "v"]
decls = true
[[native_functions]]
js_name = ""
rust_name = "date_to_iso"
layer = "jsrt"
jsrt_path = "date::to_iso"
source = "date"
args = ["Num"]
ret = "Str"
doc = ["ISO 8601 string (UTC). JS: `d.toISOString()`."]
params = ["ms"]
decls = true
[[native_functions]]
js_name = ""
rust_name = "regex_test"
layer = "jsrt"
jsrt_path = "regex::test"
source = "regex"
args = ["Str", "Str"]
ret = "Bool"
doc = ["Regex test: `pattern.test(s)`. Returns true if pattern matches."]
params = ["s", "pattern"]
decls = true
[[native_functions]]
js_name = ""
rust_name = "regex_exec"
layer = "jsrt"
jsrt_path = "regex::exec"
source = "regex"
args = ["Str", "Str", "Num"]
ret = "OptJson"
doc = ["Stateful global regex exec: `re.exec(s)` resuming at `last_index`.", "Returns `[whole, g1, .., index, lastIndex]` (char-index units) or None."]
params = ["s", "pattern", "last_index"]
decls = true
[[native_functions]]
js_name = ""
rust_name = "regex_match"
layer = "jsrt"
jsrt_path = "regex::captures"
source = "regex"
args = ["Str", "Str"]
ret = "OptJson"
doc = ["Regex match: `s.match(pattern)`. Returns the match array (as JSON) or None."]
params = ["s", "pattern"]
decls = true
[[native_functions]]
js_name = ""
rust_name = "regex_match_all"
layer = "jsrt"
jsrt_path = "regex::match_all"
source = "regex"
args = ["Str", "Str"]
ret = "OptJson"
doc = ["Global regex match: `s.match(/re/g)`. Every whole match (no groups),", "None when nothing matches."]
params = ["s", "pattern"]
decls = true
[[native_functions]]
js_name = ""
rust_name = "regex_replace"
layer = "jsrt"
jsrt_path = "regex::replace"
source = "regex"
args = ["Str", "Str", "Str"]
ret = "Str"
doc = ["Regex replace: `s.replace(pattern, replacement)`. Returns the replaced string."]
params = ["s", "pattern", "replacement"]
decls = true
[[native_functions]]
js_name = ""
rust_name = "regex_split"
layer = "jsrt"
jsrt_path = "regex::split"
source = "regex"
args = ["Str", "Str"]
ret = "VecStr"
doc = ["Regex split: `s.split(pattern)`. Returns the parts array."]
params = ["s", "pattern"]
decls = true
[[native_functions]]
js_name = "genVerifyCode"
rust_name = "gen_verify_code"
layer = "jsrt"
jsrt_path = "misc::gen_verify_code"
source = "util.js"
args = []
ret = "Num"
doc = [
    "Generate a 6-digit verify code (util.js's `genVerifyCode`).",
    "JS: `genVerifyCode()`. The draw comes from the jsrt copy of",
    "`Math.random()`, so no random source has to reach the `Host` trait.",
]
decls = false
[[native_functions]]
js_name = ""
rust_name = "get_default_ai_wait_time"
layer = "jsrt"
jsrt_path = "misc::default_ai_wait_time"
source = "ai.js"
args = []
ret = "Num"
doc = ["Default AI query wait time in ms (DAY_MS + random 0..7h).", "JS: `getDefaultAIWaitTime()` (ai.js L27, sync)."]
is_host = false
decls = false
[[native_functions]]
js_name = ""
rust_name = "js_template_stringify"
layer = "jsrt"
jsrt_path = "misc::js_template_stringify"
source = "prelude"
args = ["Json"]
ret = "Json"
doc = [
    "TemplateFunc.stringify runtime equivalent: rewrite every string leaf",
    "into its JSON-escaped body (no surrounding quotes), leaving other",
    "leaves verbatim. Pure structural recursion, so it is jsrt, not a",
    "`Host` fn or a project-owned handwritten file.",
]
is_host = false
decls = false
"#;
