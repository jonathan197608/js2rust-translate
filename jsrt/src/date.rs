//! `Date` — epoch-millisecond in, epoch-millisecond (or string) out.
//!
//! The translator lowers `new Date(x).getTime()`, `d.getFullYear()`,
//! `new Date(y, m, d)`, `d.toISOString()` … to these functions instead of to
//! per-product `Host` methods, so the semantics live in exactly one place.
//!
//! # Two parse policies, one calendar core
//!
//! [`parse`] and [`parse_strict`] share the calendar arithmetic (`from_ymd`,
//! `days_from_civil`) but pin different contracts, each backed by its
//! consumer's gate: the lenient wall-clock `parse` is what translated corpus
//! code runs; the strict `parse_strict` is the quickjs/V8-verified grammar
//! predicate evaluators need. Do not "unify" the policies — the corpus model
//! ignores zone suffixes on purpose (honouring them would shift half the
//! corpus by eight hours).
//!
//! # Time zone is a parameter
//!
//! `tz_offset_sec` is seconds east of UTC (`28800` = `+08:00`). Every getter
//! and constructor takes it explicitly; nothing here reads `TZ`, `chrono`'s
//! local zone, or a process-wide setting. A project that wants local-time
//! components passes its offset from config.
//!
//! The corpus today runs the **wall-clock UTC** model (`tz_offset_sec = 0`):
//! [`parse`] reads a zone-less string as UTC and the getters read UTC back, so
//! the two offsets cancel and a `20:00` timestamp stays on its own day.
//! switching to `+08:00` is a config change, not a code change — see
//! DESIGN_host_minimization §5.1.1 (private corpus repo archive).

/// Milliseconds per day.
pub const DAY_MS: i64 = 86_400_000;
/// Milliseconds per hour.
pub const HOUR_MS: i64 = 3_600_000;
/// Milliseconds per minute.
pub const MINUTE_MS: i64 = 60_000;
/// Milliseconds per second.
pub const SECOND_MS: i64 = 1_000;

/// Calendar components of one instant, in the caller's time zone.
///
/// `month` is **0-based** (JS `getMonth()`), `milli` is the sub-second part.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Parts {
    pub year: i64,
    pub month: i64,
    pub day: i64,
    pub hour: i64,
    pub minute: i64,
    pub second: i64,
    pub milli: i64,
}

/// Parse an ISO-8601 / DB timestamp into epoch milliseconds.
///
/// Accepts `YYYY-MM-DD` and `YYYY-MM-DD[T ]HH:MM:SS`, which is what the corpus
/// stores. A zone-less string is read as **UTC** (see the module note), and a
/// trailing `.mmm` or `Z`/`±HH:MM` suffix is **ignored** on purpose — the
/// wall-clock model has no place for it, and silently honouring it would shift
/// half the corpus by eight hours.
///
/// Invalid input yields `0`: JS gives `NaN`, but `NaN` never round-trips
/// through JSON and the corpus never compares it downstream (`null -> 0`,
/// the same policy the JSON-leaf reads use).
///
/// ES: 21.4.3.2 Date.parse ( string ) [+ 21.4.1.2 Date Time String Format]
/// divergence: invalid input -> 0 (JS: NaN); `.mmm`/`Z`/`±HH:MM` suffixes
/// ignored by design (wall-clock UTC model), ES would honour them.
pub fn parse(s: &str) -> i64 {
    let s = s.trim();
    if s.len() < 10 {
        return 0;
    }
    let year: i64 = match s.get(0..4).and_then(|v| v.parse().ok()) {
        Some(v) => v,
        None => return 0,
    };
    let month: i64 = match s.get(5..7).and_then(|v| v.parse().ok()) {
        Some(v) => v,
        None => return 0,
    };
    let day: i64 = match s.get(8..10).and_then(|v| v.parse().ok()) {
        Some(v) => v,
        None => return 0,
    };
    let (hour, minute, second) = if s.len() >= 19 {
        (
            s.get(11..13).and_then(|v| v.parse().ok()).unwrap_or(0),
            s.get(14..16).and_then(|v| v.parse().ok()).unwrap_or(0),
            s.get(17..19).and_then(|v| v.parse().ok()).unwrap_or(0),
        )
    } else {
        (0, 0, 0)
    };
    from_ymd(year, month - 1, day, hour, minute, second, 0)
}

/// Strict `Date.parse` — the quickjs/V8-verified grammar.
///
/// Parses `YYYY-M-D[ T]HH:MM[:SS[.mmm]][Z|±HH[:MM]]`: month/day accept 1–2
/// digits in the **date-only** legacy form (zero-padded date-only is UTC per
/// the ECMAScript date-only form; the non-padded legacy form is read at
/// `wall_tz_sec`, matching quickjs/Node), a string with a time part requires
/// the zero-padded ISO date, and `24:00:00[.000]` rolls to the next midnight.
/// A trailing `Z`/`±HH:MM` suffix is **honoured** (unlike [`parse`]).
/// Invalid calendar days (`2024-02-30`), bad ranges and trailing garbage
/// yield `None`; the caller maps that to its own failure value (`NaN`, `0`
/// …).
///
/// The epoch is assembled by the shared column [`from_ymd`], so both parse
/// policies cannot drift apart on the calendar arithmetic.
///
/// ES: 21.4.3.2 Date.parse ( string ) [+ 21.4.1.2 Date Time String Format]
pub fn parse_strict(src: &str, wall_tz_sec: i64) -> Option<i64> {
    let s = src.trim();
    let b = s.as_bytes();
    let year = digits(b, 0, 4)? as i64;
    if b.get(4) != Some(&b'-') {
        return None;
    }
    // 月/日各 1–2 位（date-only legacy 对齐）；带时间的非零填充
    // （`2024-1-1T00:00:00`）quickjs/Node 一律拒绝，见下方校验。
    let (month, p1) = digits_len(b, 5, 2)?;
    let month = month as i64;
    if b.get(p1) != Some(&b'-') {
        return None;
    }
    let (day, mut i) = digits_len(b, p1 + 1, 2)?;
    let day = day as i64;
    let padded_date = p1 == 7 && i == 10;

    let mut hour = 0i64;
    let mut min = 0i64;
    let mut sec = 0i64;
    let mut milli = 0i64;
    let mut zone: Option<i64> = None;
    let mut has_time = false;

    if i < b.len() {
        has_time = true;
        match b[i] {
            b'T' | b't' | b' ' => i += 1,
            _ => return None,
        }
        // 带 ISO 时间时日期部分必须严格零填充（`2024-1-1T00:00:00` quickjs 为 NaN）
        if !padded_date {
            return None;
        }
        // 时间部分保持严格 2 位（`00`），与 quickjs 带 ISO 时间的行为一致
        hour = digits(b, i, 2)? as i64;
        i += 2;
        if i >= b.len() || b[i] != b':' {
            return None;
        }
        i += 1;
        min = digits(b, i, 2)? as i64;
        i += 2;
        if i < b.len() && b[i] == b':' {
            i += 1;
            sec = digits(b, i, 2)? as i64;
            i += 2;
            if i < b.len() && b[i] == b'.' {
                i += 1;
                let start = i;
                while i < b.len() && b[i].is_ascii_digit() {
                    i += 1;
                }
                let n = i - start;
                // JS 接受任意位数的小数秒，只保留毫秒（其余截断）
                if n == 0 {
                    return None;
                }
                let mut frac = 0i64;
                for k in 0..3 {
                    frac = frac * 10 + i64::from(if k < n { b[start + k] - b'0' } else { 0 });
                }
                milli = frac;
            }
        }
        if i < b.len() {
            match b[i] {
                b'Z' | b'z' => {
                    zone = Some(0);
                    i += 1;
                }
                b'+' | b'-' => {
                    let neg = b[i] == b'-';
                    i += 1;
                    let zh = digits(b, i, 2)? as i64;
                    i += 2;
                    if i < b.len() && b[i] == b':' {
                        i += 1;
                    }
                    let zm = digits(b, i, 2)? as i64;
                    i += 2;
                    if zh > 23 || zm > 59 {
                        return None;
                    }
                    let off = zh * 3_600 + zm * 60;
                    zone = Some(if neg { -off } else { off });
                }
                _ => return None,
            }
        }
    }
    if i != b.len() {
        return None;
    }

    if !(1..=12).contains(&month) {
        return None;
    }
    if day < 1 || day > days_in_month(year, month) {
        return None;
    }
    // `24:00:00[.000]` 是唯一的合法 24 点形态：exact 次日零点（Node/quickjs 实测
    // `24:00:00.000` 也滚动）；`24:01`、`24:00:01` 等仍拒绝
    let midnight_rollover = hour == 24 && min == 0 && sec == 0 && milli == 0;
    if !midnight_rollover && (hour > 23 || min > 59 || sec > 59) {
        return None;
    }

    // 无时区后缀的时区判定（对齐 quickjs 的三种路径）：
    // - 零填充 date-only 按 UTC（ECMAScript Date-only 形式）；
    // - 非零填充 date-only（`2024-1-1`）与带时间的形式按 `wall_tz_sec`。
    let tz = zone.unwrap_or(if has_time || !padded_date {
        wall_tz_sec
    } else {
        0
    });
    if midnight_rollover {
        Some(from_ymd(year, month - 1, day + 1, 0, 0, 0, tz))
    } else {
        Some(from_ymd(year, month - 1, day, hour, min, sec, tz) + milli)
    }
}

/// 从 `b[at..]` 读 1–`max` 位十进制数，返回值与消费后的位置；无数字返回 `None`。
fn digits_len(b: &[u8], at: usize, max: usize) -> Option<(u32, usize)> {
    let mut i = at;
    let mut v = 0u32;
    let mut n = 0usize;
    while i < b.len() && n < max && b[i].is_ascii_digit() {
        v = v * 10 + u32::from(b[i] - b'0');
        i += 1;
        n += 1;
    }
    if n == 0 {
        return None;
    }
    Some((v, i))
}

/// 从 `b[at..at+n]` 读 `n` 位十进制数；越界或含非数字返回 `None`。
fn digits(b: &[u8], at: usize, n: usize) -> Option<u32> {
    let end = at.checked_add(n)?;
    let slice = b.get(at..end)?;
    let mut v = 0u32;
    for &c in slice {
        if !c.is_ascii_digit() {
            return None;
        }
        v = v * 10 + u32::from(c - b'0');
    }
    Some(v)
}

/// 该年该月的天数（`month` 必须已校验在 1..=12）。
fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ if is_leap(year) => 29,
        _ => 28,
    }
}

fn is_leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// Split an instant into calendar components at `tz_offset_sec`.
/// ES: none (project helper — the LocalTZA arithmetic shared by the
/// 21.4.4.x getters below; every AO in that family is expressed through
/// this struct).
pub fn parts(ms: i64, tz_offset_sec: i64) -> Parts {
    let local = ms.saturating_add(tz_offset_sec.saturating_mul(SECOND_MS));
    let days = local.div_euclid(DAY_MS);
    let rem = local.rem_euclid(DAY_MS);
    let (year, month, day) = civil_from_days(days);
    Parts {
        year,
        month: month - 1,
        day,
        hour: rem / HOUR_MS,
        minute: (rem % HOUR_MS) / MINUTE_MS,
        second: (rem % MINUTE_MS) / SECOND_MS,
        milli: rem % SECOND_MS,
    }
}

/// `new Date(year, month, day, hour, minute, second)` — `month` is 0-based.
///
/// Like the JS constructor, an out-of-range `day` rolls over into the
/// neighbouring month (that is how the corpus writes "last day of the
/// previous month": `new Date(y, m, 0)`). Out-of-range **months** are not
/// normalised; no corpus site does that.
///
/// ES: 21.4.2.1 Date ( year, month [ , day [ , hours [ , minutes [ , seconds ] ] ] ] )
/// divergence: out-of-range months are NOT normalised (ES MakeDay
/// normalises them); no corpus site sends one.
pub fn from_ymd(
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    tz_offset_sec: i64,
) -> i64 {
    let days = days_from_civil(year, month + 1, day);
    let local = days * DAY_MS + hour * HOUR_MS + minute * MINUTE_MS + second * SECOND_MS;
    local - tz_offset_sec * SECOND_MS
}

/// `d.getFullYear()`
/// ES: 21.4.4.4 Date.prototype.getFullYear ( )
pub fn year(ms: i64, tz_offset_sec: i64) -> i64 {
    parts(ms, tz_offset_sec).year
}

/// `d.getMonth()` — 0-based.
/// ES: 21.4.4.8 Date.prototype.getMonth ( )
pub fn month(ms: i64, tz_offset_sec: i64) -> i64 {
    parts(ms, tz_offset_sec).month
}

/// `d.getDate()` — day of month, 1-based.
/// ES: 21.4.4.2 Date.prototype.getDate ( )
pub fn day(ms: i64, tz_offset_sec: i64) -> i64 {
    parts(ms, tz_offset_sec).day
}

/// `d.getHours()`
/// ES: 21.4.4.5 Date.prototype.getHours ( )
pub fn hour(ms: i64, tz_offset_sec: i64) -> i64 {
    parts(ms, tz_offset_sec).hour
}

/// `d.getMinutes()`
/// ES: 21.4.4.7 Date.prototype.getMinutes ( )
pub fn minute(ms: i64, tz_offset_sec: i64) -> i64 {
    parts(ms, tz_offset_sec).minute
}

/// `d.getSeconds()`
/// ES: 21.4.4.9 Date.prototype.getSeconds ( )
pub fn second(ms: i64, tz_offset_sec: i64) -> i64 {
    parts(ms, tz_offset_sec).second
}

/// `d.getMilliseconds()` — the sub-second part, time-zone independent.
/// ES: 21.4.4.6 Date.prototype.getMilliseconds ( )
pub fn milli(ms: i64) -> i64 {
    ms.rem_euclid(SECOND_MS)
}

/// `d.setHours(h, m, s, ms)` — replaces the whole time-of-day.
/// ES: 21.4.4.22 Date.prototype.setHours ( hour [ , minute [ , second [ , ms ] ] ] )
pub fn set_hours(
    ms: i64,
    hour: i64,
    minute: i64,
    second: i64,
    milli: i64,
    tz_offset_sec: i64,
) -> i64 {
    let p = parts(ms, tz_offset_sec);
    from_ymd(p.year, p.month, p.day, hour, minute, second, tz_offset_sec)
        + milli.rem_euclid(SECOND_MS)
}

/// `d.setDate(day)` — keeps month, year and time-of-day.
/// ES: 21.4.4.20 Date.prototype.setDate ( day )
pub fn set_day(ms: i64, day: i64, tz_offset_sec: i64) -> i64 {
    let p = parts(ms, tz_offset_sec);
    from_ymd(
        p.year,
        p.month,
        day,
        p.hour,
        p.minute,
        p.second,
        tz_offset_sec,
    ) + p.milli
}

/// `d.setFullYear(year)`
/// ES: 21.4.4.21 Date.prototype.setFullYear ( year [ , month [ , day ] ] )
/// note: corpus `setYear` sites are lowered here (setFullYear semantics);
/// the Annex B.2.4.8 setYear two-digit behaviour is NOT reproduced — no
/// corpus site uses it.
pub fn set_year(ms: i64, year: i64, tz_offset_sec: i64) -> i64 {
    let p = parts(ms, tz_offset_sec);
    from_ymd(
        year,
        p.month,
        p.day,
        p.hour,
        p.minute,
        p.second,
        tz_offset_sec,
    ) + p.milli
}

/// `d.setMonth(month, day)` — `month` is 0-based.
/// ES: 21.4.4.25 Date.prototype.setMonth ( month [ , day ] )
pub fn set_month(ms: i64, month: i64, day: i64, tz_offset_sec: i64) -> i64 {
    let p = parts(ms, tz_offset_sec);
    from_ymd(
        p.year,
        month,
        day,
        p.hour,
        p.minute,
        p.second,
        tz_offset_sec,
    ) + p.milli
}

/// Java-style formatting (`yyyy MM dd HH mm ss SSS`) of `ms` at `tz_offset_sec`.
/// ES: none (project dialect — Java `SimpleDateFormat` tokens, not an
/// ECMA-262 formatter; toLocaleString is never used by the corpus).
///
/// Tokens are substituted longest-first so `yyyy` never degrades into
/// `yy` + `yy`; `SSS` is matched after `ss` (different case, no collision).
/// Unrecognised characters pass through, which is what makes patterns like
/// `"yyyy-MM-ddTHH:mm:ss.SSS+08:00"` work — the `+08:00` is a literal.
pub fn format(ms: i64, pattern: &str, tz_offset_sec: i64) -> String {
    let p = parts(ms, tz_offset_sec);
    pattern
        .replace("yyyy", &format!("{:04}", p.year))
        .replace("yy", &format!("{:02}", p.year.rem_euclid(100)))
        .replace("MM", &format!("{:02}", p.month + 1))
        .replace("dd", &format!("{:02}", p.day))
        .replace("HH", &format!("{:02}", p.hour))
        .replace("mm", &format!("{:02}", p.minute))
        .replace("ss", &format!("{:02}", p.second))
        .replace("SSS", &format!("{:03}", p.milli))
}

/// `d.getDay()` — 0 = Sunday. Local weekday, so `tz_offset_sec` matters near
/// midnight (a 20:00 UTC instant is already the next day at `+08:00`).
/// ES: 21.4.4.3 Date.prototype.getDay ( )
pub fn day_of_week(ms: i64, tz_offset_sec: i64) -> i64 {
    let local = ms.saturating_add(tz_offset_sec.saturating_mul(SECOND_MS));
    let days = local.div_euclid(DAY_MS);
    // 1970-01-01 was a Thursday (4); shift so 0 = Sunday.
    (days + 4).rem_euclid(7)
}

/// JS-named component getter dispatch — `date[method]()` with a runtime
/// method name (sync.js convertTimeFormat: `method = formatTokens[token]`,
/// `value = date[method]()`). Wall-clock UTC model (`tz_offset_sec = 0`),
/// the same convention as [`parse`]. jsrt calls are infallible expressions
/// (no `?` at call sites), so an unknown component name panics — the Rust
/// analog of the TypeError JS throws for a missing Date method; no corpus
/// site reaches one.
///
/// ES: aggregate over 21.4.4.2/3/4/5/6/7/8/9 + 21.4.4.24 getTime ( )
/// divergence: `getYear` (Annex B.2.4.9) is folded to getFullYear here;
/// no corpus site tests the two-digit difference.
pub fn component_get(ms: i64, component: &str) -> i64 {
    match component {
        "getFullYear" | "getYear" => year(ms, 0),
        "getMonth" => month(ms, 0),
        "getDate" => day(ms, 0),
        "getHours" => hour(ms, 0),
        "getMinutes" => minute(ms, 0),
        "getSeconds" => second(ms, 0),
        "getMilliseconds" => milli(ms),
        "getDay" => day_of_week(ms, 0),
        "getTime" => ms,
        other => panic!("date: unknown component getter `{other}`"),
    }
}

/// JS-named component setter dispatch — `date.setMinutes(v)` family. Every
/// setter keeps the parts it does not name, exactly like JS (setMonth keeps
/// the day-of-month, so `setMonth(12)` rolls into the next January).
///
/// ES: aggregate over 21.4.4.20/21/22/25 + setTime family
/// (setDate/setHours/setFullYear/setMonth/setMinutes/…).
pub fn component_set(ms: i64, component: &str, v: i64) -> i64 {
    match component {
        "setFullYear" => set_year(ms, v, 0),
        "setMonth" => set_month(ms, v, day(ms, 0), 0),
        "setDate" => set_day(ms, v, 0),
        "setHours" => set_hours(ms, v, minute(ms, 0), second(ms, 0), milli(ms), 0),
        "setMinutes" => {
            let p = parts(ms, 0);
            from_ymd(p.year, p.month, p.day, p.hour, v, p.second, 0) + p.milli
        }
        "setSeconds" => {
            let p = parts(ms, 0);
            from_ymd(p.year, p.month, p.day, p.hour, p.minute, v, 0) + p.milli
        }
        "setMilliseconds" => ms - milli(ms) + v.rem_euclid(SECOND_MS),
        other => panic!("date: unknown component setter `{other}`"),
    }
}

/// `d.toISOString()` — always UTC, so no `tz_offset_sec`.
///
/// JS emits `±YYYYYY` for years outside `0000..9999`; the corpus never leaves
/// the four-digit range, so this stays a plain `{:04}`.
///
/// ES: 21.4.4.36 Date.prototype.toISOString ( )
/// divergence: out-of-range years format as `{:04}` (ES extends with ±);
/// corpus never leaves 0000..=9999.
pub fn to_iso(ms: i64) -> String {
    let p = parts(ms, 0);
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        p.year,
        p.month + 1,
        p.day,
        p.hour,
        p.minute,
        p.second,
        p.milli
    )
}

/// Proleptic Gregorian day count from 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * m + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Inverse of [`days_from_civil`] → `(year, month 1-based, day)`.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TZ: i64 = 28_800;

    #[test]
    fn parse_reads_zone_less_strings_as_utc() {
        // 2024-01-01T00:00:00Z
        assert_eq!(parse("2024-01-01 00:00:00"), 1_704_067_200_000);
        assert_eq!(parse("2024-01-01"), 1_704_067_200_000);
        // A date-only string has no time part; the day starts at 00:00.
        assert_eq!(parse("1970-01-01 00:00:00"), 0);
        assert_eq!(parse("not a date"), 0);
        assert_eq!(parse(""), 0);
    }

    #[test]
    fn getters_round_trip_through_the_constructor() {
        let ms = from_ymd(2024, 5, 15, 13, 45, 30, TZ);
        assert_eq!(year(ms, TZ), 2024);
        assert_eq!(month(ms, TZ), 5, "0-based month survives the round trip");
        assert_eq!(day(ms, TZ), 15);
        assert_eq!(hour(ms, TZ), 13);
        assert_eq!(minute(ms, TZ), 45);
        assert_eq!(second(ms, TZ), 30);
    }

    #[test]
    fn a_zero_offset_keeps_the_wall_clock_day() {
        // The corpus model: parse as UTC, read back as UTC -> same day.
        let ms = parse("2024-12-31 20:00:00");
        assert_eq!(format(ms, "yyyyMMdd", 0), "20241231");
        // At +08:00 the same instant is already the next day.
        assert_eq!(format(ms, "yyyyMMdd", TZ), "20250101");
    }

    #[test]
    fn formatting_substitutes_every_documented_token() {
        let ms = from_ymd(2024, 0, 5, 3, 7, 9, TZ) + 42;
        assert_eq!(
            format(ms, "yyyy-MM-dd HH:mm:ss SSS", TZ),
            "2024-01-05 03:07:09 042"
        );
        // `yy` is the two-digit year, not a prefix of `yyyy`.
        assert_eq!(format(ms, "yy/yyMM", TZ), "24/2401");
        // Literal text (including a zone label) passes through untouched.
        assert_eq!(
            format(ms, "yyyy-MM-ddTHH:mm:ss.SSS+08:00", TZ),
            "2024-01-05T03:07:09.042+08:00"
        );
    }

    #[test]
    fn iso_is_always_utc() {
        let ms = from_ymd(2024, 0, 5, 3, 7, 9, TZ) + 42;
        assert_eq!(to_iso(ms), "2024-01-04T19:07:09.042Z");
    }

    #[test]
    fn milliseconds_are_the_sub_second_part() {
        assert_eq!(milli(1_704_067_200_042), 42);
        assert_eq!(milli(1_704_067_200_000), 0);
        // Negative instants keep a positive sub-second (JS `getMilliseconds`).
        assert_eq!(milli(-1), 999);
    }

    #[test]
    fn day_of_week_matches_the_calendar() {
        // 2024-01-01 was a Monday.
        assert_eq!(day_of_week(parse("2024-01-01 00:00:00"), 0), 1);
        // 1970-01-01 was a Thursday.
        assert_eq!(day_of_week(0, 0), 4);
        // Same instant, but local time is already Tuesday at +08:00 … no:
        // 2024-01-01T00:00Z + 8h is still Monday the 1st, 08:00.
        assert_eq!(day_of_week(parse("2024-01-01 00:00:00"), TZ), 1);
    }

    #[test]
    fn setters_keep_the_parts_they_do_not_name() {
        let ms = from_ymd(2024, 5, 15, 13, 45, 30, TZ) + 7;
        let day_shifted = set_day(ms, 1, TZ);
        assert_eq!(
            format(day_shifted, "yyyy-MM-dd HH:mm:ss SSS", TZ),
            "2024-06-01 13:45:30 007"
        );
        let month_shifted = set_month(ms, 0, 20, TZ);
        assert_eq!(
            format(month_shifted, "yyyy-MM-dd HH:mm:ss", TZ),
            "2024-01-20 13:45:30"
        );
        let hours_shifted = set_hours(ms, 0, 0, 0, 0, TZ);
        assert_eq!(
            format(hours_shifted, "yyyy-MM-dd HH:mm:ss SSS", TZ),
            "2024-06-15 00:00:00 000"
        );
        let year_shifted = set_year(ms, 2020, TZ);
        assert_eq!(
            format(year_shifted, "yyyy-MM-dd HH:mm:ss", TZ),
            "2020-06-15 13:45:30"
        );
    }

    #[test]
    fn a_zero_day_rolls_into_the_previous_month() {
        // `new Date(2024, 2, 0)` is 2024-02-29 (the corpus' "last day of
        // last month" idiom).
        let ms = from_ymd(2024, 2, 0, 0, 0, 0, TZ);
        assert_eq!(format(ms, "yyyy-MM-dd", TZ), "2024-02-29");
    }

    #[test]
    fn component_getters_match_the_named_methods() {
        let ms = from_ymd(2024, 4, 20, 7, 8, 9, 0) + 5;
        assert_eq!(component_get(ms, "getFullYear"), 2024);
        assert_eq!(component_get(ms, "getMonth"), 4, "0-based");
        assert_eq!(component_get(ms, "getDate"), 20);
        assert_eq!(component_get(ms, "getHours"), 7);
        assert_eq!(component_get(ms, "getMinutes"), 8);
        assert_eq!(component_get(ms, "getSeconds"), 9);
        assert_eq!(component_get(ms, "getMilliseconds"), 5);
        assert_eq!(component_get(ms, "getTime"), ms);
        assert!(std::panic::catch_unwind(|| component_get(ms, "nope")).is_err());
    }

    #[test]
    fn component_setters_keep_unnamed_parts() {
        let ms = from_ymd(2024, 5, 15, 13, 45, 30, 0) + 7;
        // setMonth keeps the day (and rolls when out of range).
        let shifted = component_set(ms, "setMonth", 12);
        assert_eq!(
            format(shifted, "yyyy-MM-dd HH:mm:ss", 0),
            "2025-01-15 13:45:30"
        );
        // setMinutes/setSeconds keep hour and the rest.
        let mins = component_set(ms, "setMinutes", 2);
        assert_eq!(format(mins, "HH:mm:ss", 0), "13:02:30");
        let secs = component_set(ms, "setSeconds", 59);
        assert_eq!(format(secs, "HH:mm:ss", 0), "13:45:59");
        // setFullYear keeps month/day.
        let yrs = component_set(ms, "setFullYear", 2020);
        assert_eq!(format(yrs, "yyyy-MM-dd", 0), "2020-06-15");
        assert!(std::panic::catch_unwind(|| component_set(ms, "nope", 1)).is_err());
    }

    // --- strict parse (the quickjs/V8-verified grammar) -------------------
    // Pins carried over from the predicate evaluator's date contract; the
    // wall zone there is +08:00 (28_800).

    const WALL_TZ: i64 = 28_800;
    /// `2024-01-01T08:00:00+08:00` is 1704067200000.
    const ANCHOR: i64 = 1_704_067_200_000;

    #[test]
    fn strict_parses_iso_forms() {
        assert_eq!(
            parse_strict("2024-01-01T08:00:00+08:00", WALL_TZ),
            Some(ANCHOR)
        );
        assert_eq!(parse_strict("2024-01-01T00:00:00Z", WALL_TZ), Some(ANCHOR));
        assert_eq!(parse_strict("2024-01-01 08:00:00", WALL_TZ), Some(ANCHOR));
        assert_eq!(parse_strict("2024-01-01T08:00", WALL_TZ), Some(ANCHOR));
        assert_eq!(
            parse_strict("  2024-01-01T08:00:00  ", WALL_TZ),
            Some(ANCHOR)
        );
        // 純日期按 UTC（ECMAScript Date-only），带时间才按墙钟时区
        assert_eq!(parse_strict("2024-01-01", WALL_TZ), Some(ANCHOR));
        assert_eq!(
            parse_strict("2024-01-01T00:00:00", WALL_TZ),
            Some(ANCHOR - 8 * 3_600_000)
        );
        assert_eq!(
            parse_strict("2023-12-31T16:00:00Z", WALL_TZ),
            parse_strict("2024-01-01T00:00:00", WALL_TZ)
        );
        assert_eq!(
            parse_strict("2024-01-01T08:00:00.123+08:00", WALL_TZ)
                .zip(parse_strict("2024-01-01T08:00:00+08:00", WALL_TZ))
                .map(|(a, b)| a - b),
            Some(123)
        );
    }

    #[test]
    fn strict_rejects_invalid_and_non_iso() {
        for src in [
            "",
            "   ",
            "abc",
            "2024-02-30",
            "2023-02-29",
            "2024-13-01",
            "2024-00-01",
            "2024-01-00",
            // 24 点只允许分秒全零（滚动次日），25 点与 24:01 拒绝
            "2024-01-01T25:00:00",
            "2024-01-01T24:01:00",
            "2024-01-01T08:60:00",
            "2024-01-01T08:00:60",
            "2024-01-01T08",
            // 带时间的非零填充拒绝（quickjs 一致）；date-only 的 1–2 位接受
            "2024-1-1T00:00:00",
            "01/02/2024",
            "2024/01/01",
            "Jan 1 2024",
            "2001",
            "1",
            "2024-01",
            "2024-01-01T08:00:00+8:00",
            "2024-01-01T08:00:00Zx",
            "1704067200000",
        ] {
            assert_eq!(parse_strict(src, WALL_TZ), None, "{src}");
        }
    }

    #[test]
    fn strict_date_only_accepts_one_or_two_digit_month_day() {
        // 非零填充 date-only 走 legacy 路径，按墙钟时区解释（零填充按 UTC）：
        // 2024-01-01 UTC 午夜是 1704067200000，减 8 小时即 1704038400000。带时间则严格 2 位。
        assert_eq!(parse_strict("2024-1-01", WALL_TZ), Some(1_704_038_400_000));
        assert_eq!(parse_strict("2024-01-1", WALL_TZ), Some(1_704_038_400_000));
        assert_eq!(parse_strict("2024-1-1", WALL_TZ), Some(1_704_038_400_000));
        assert_eq!(
            parse_strict("2024-2-9", WALL_TZ),
            parse_strict("2024-02-09", WALL_TZ).map(|ms| ms - 28_800_000)
        );
        // 非法值仍拒绝
        assert_eq!(parse_strict("2024-13-1", WALL_TZ), None);
        assert_eq!(parse_strict("2024-1-32", WALL_TZ), None);
        assert_eq!(parse_strict("2024--1-1", WALL_TZ), None);
        assert_eq!(parse_strict("2024-123-1", WALL_TZ), None);
    }

    #[test]
    fn strict_midnight_2400_rolls_to_next_day() {
        assert_eq!(
            parse_strict("2024-01-01T24:00:00", WALL_TZ),
            parse_strict("2024-01-02T00:00:00", WALL_TZ)
        );
        assert_eq!(
            parse_strict("2024-01-01T24:00:00Z", WALL_TZ),
            parse_strict("2024-01-02T00:00:00Z", WALL_TZ)
        );
        assert_eq!(
            parse_strict("2023-12-31T24:00:00", WALL_TZ),
            parse_strict("2024-01-01T00:00:00", WALL_TZ)
        );
        // 带毫秒的 24:00:00.000 同样滚动（Node/quickjs 实测一致）
        assert_eq!(
            parse_strict("2024-01-01T24:00:00.000", WALL_TZ),
            parse_strict("2024-01-02T00:00:00", WALL_TZ)
        );
    }

    #[test]
    fn strict_leap_day_and_month_ends() {
        assert!(parse_strict("2024-02-29", WALL_TZ).is_some());
        assert!(parse_strict("2000-02-29", WALL_TZ).is_some());
        assert!(parse_strict("1900-02-29", WALL_TZ).is_none());
        assert!(parse_strict("2024-04-30", WALL_TZ).is_some());
        assert!(parse_strict("2024-04-31", WALL_TZ).is_none());
        assert!(parse_strict("2024-12-31", WALL_TZ).is_some());
    }

    #[test]
    fn strict_offset_sign_is_applied() {
        // 同一墙钟，-05:00 的绝对时刻比 +08:00 晚 13 小时
        let east = parse_strict("2024-01-01T08:00:00+08:00", WALL_TZ);
        let west = parse_strict("2024-01-01T08:00:00-05:00", WALL_TZ);
        assert_eq!(west.zip(east).map(|(w, e)| w - e), Some(13 * 3_600_000));
    }

    #[test]
    fn strict_wall_zone_is_a_parameter_not_a_global() {
        // The same zone-less string shifts exactly by the parameter: a
        // wall-clock midnight at +08:00 is 1704038400000 (= 2023-12-31T16:00Z).
        assert_eq!(
            parse_strict("2024-01-01T00:00:00", WALL_TZ),
            Some(1_704_038_400_000)
        );
        assert_eq!(
            parse_strict("2023-12-31T16:00:00Z", WALL_TZ),
            Some(1_704_038_400_000)
        );
        // With wall_tz = 0 the zone-less form is plain UTC.
        assert_eq!(parse_strict("2024-01-01T00:00:00", 0), Some(ANCHOR));
        assert_eq!(
            parse_strict("2024-01-01T00:00:00Z", 0),
            parse_strict("2024-01-01T00:00:00", 0)
        );
    }
}
