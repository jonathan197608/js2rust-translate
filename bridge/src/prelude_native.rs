//! prelude_native.rs — JS global string codecs as plain Rust fns.
//!
//! Four JS globals survive into generated code as free functions:
//! `encodeURIComponent` / `decodeURIComponent` / `escape` / `unescape`.
//! Everything else the old script prelude provided (truthiness, dynamic
//! indexing, `Math.*` on `Dynamic`, callback plumbing, …) went away with the
//! Rhai tier — the Rust translator emits typed code for all of it.
//!
//! Parity anchors (probed against the old script prelude before porting):
//! - `encode_uri_component` percent-encodes UTF-8 bytes outside
//!   `A-Za-z0-9-_.!~*'()`, so non-ASCII input becomes multi-byte `%XX` runs.
//! - `decode_uri_component` is fallible exactly like JS (`URIError` on a
//!   malformed `%` run); callers emit `?` and surface it as the handler `Err`.
//! - `unescape` is the legacy global: `%uXXXX` → that code unit, `%XX` →
//!   U+00XX (a Latin-1 code unit, NOT a UTF-8 byte), anything else verbatim.
//!   The corpus idiom `unescape(encodeURIComponent(s))` reads `s`'s UTF-8
//!   bytes back one-char-per-byte; the Latin-1 reading keeps that byte-exact.
//! - `escape` is the legacy global: alphanumerics plus `@*_+-./` pass
//!   through, code units ≤ 0xFF become `%XX`, the rest `%uXXXX`.

const HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";

/// Percent-encode every byte outside the JS `encodeURIComponent` unreserved
/// set (`A-Za-z0-9-_.!~*'()`). The input's UTF-8 bytes are encoded, so
/// non-ASCII characters become multi-byte `%XX` runs, matching JS.
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        let keep = matches!(b,
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9'
            | b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')');
        if keep {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX_DIGITS[(b >> 4) as usize] as char);
            out.push(HEX_DIGITS[(b & 0xF) as usize] as char);
        }
    }
    out
}

/// Value of one hex digit (either case), `None` when not hex.
fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Percent-decode `%XX` runs into bytes and interpret the result as UTF-8.
/// A malformed sequence is an error, mirroring JS `decodeURIComponent`
/// throwing `URIError`.
fn percent_decode(s: &str) -> Result<String, String> {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err("URIError: malformed URI sequence".to_string());
            }
            match (hex_digit(bytes[i + 1]), hex_digit(bytes[i + 2])) {
                (Some(h), Some(l)) => out.push(h * 16 + l),
                _ => return Err("URIError: malformed URI sequence".to_string()),
            }
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).map_err(|_| "URIError: malformed URI sequence".to_string())
}

/// JS legacy `unescape`: `%uXXXX` → that code unit, `%XX` → U+00XX (a
/// Latin-1 code unit, NOT a UTF-8 byte), anything else verbatim.
fn js_unescape(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '%' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        if i + 5 < chars.len() && chars[i + 1] == 'u' {
            let hex: String = chars[i + 2..i + 6].iter().collect();
            if let Ok(v) = u16::from_str_radix(&hex, 16) {
                out.push(char::from_u32(v as u32).unwrap_or('\u{FFFD}'));
                i += 6;
                continue;
            }
        }
        if i + 2 < chars.len() {
            if let (Some(h), Some(l)) = (chars[i + 1].to_digit(16), chars[i + 2].to_digit(16)) {
                out.push(char::from_u32(h * 16 + l).unwrap_or('\u{FFFD}'));
                i += 3;
                continue;
            }
        }
        out.push('%');
        i += 1;
    }
    out
}

/// JS legacy `escape`: alphanumerics plus `@*_+-./` pass through, other
/// code units ≤ 0xFF become `%XX` and the rest `%uXXXX`.
fn js_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let keep =
            c.is_ascii_alphanumeric() || matches!(c, '@' | '*' | '_' | '+' | '-' | '.' | '/');
        if keep {
            out.push(c);
        } else if (c as u32) <= 0xFF {
            let b = c as u8;
            out.push('%');
            out.push(HEX_DIGITS[(b >> 4) as usize] as char);
            out.push(HEX_DIGITS[(b & 0xF) as usize] as char);
        } else {
            out.push_str(&format!("%u{:04X}", c as u32 & 0xFFFF));
        }
    }
    out
}

/// JS global `encodeURIComponent(s)` — percent-encode every UTF-8 byte
/// except `A-Za-z0-9-_.!~*'()`.
/// ES: 19.5.5.1 encodeURIComponent ( uriComponent ) [+ 19.5.4.1 Encode]
/// (current draft renumbered: 19.2.6.4 / 19.2.6.5)
pub fn encode_uri_component(s: &str) -> String {
    percent_encode(s)
}

/// JS global `decodeURIComponent(s)`. Malformed `%` sequences raise
/// (JS throws `URIError`).
/// ES: 19.5.5.2 decodeURIComponent ( encodedURIComponent ) [+ 19.5.4.2 Decode]
/// (current draft renumbered: 19.2.6.2 / 19.2.6.6)
pub fn decode_uri_component(s: &str) -> Result<String, String> {
    percent_decode(s)
}

/// JS legacy global `unescape(s)` (`%uXXXX` / `%XX` → Latin-1 code unit).
/// ES: B.2.2 unescape ( string ) [+ B.2.2.1 Unescape ( sourceString )]
/// (Annex B; verified by slug convention, cross-check lands with S3 test262)
pub fn unescape(s: &str) -> String {
    js_unescape(s)
}

/// JS legacy global `escape(s)`.
/// ES: B.2.1 escape ( string ) [+ B.2.1.1 Escape ( sourceCharacter, firstHexDigit, secondHexDigit )]
/// (Annex B; verified by slug convention, cross-check lands with S3 test262)
pub fn escape(s: &str) -> String {
    js_escape(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_uri_component_keeps_js_unreserved_set() {
        assert_eq!(encode_uri_component("aZ0-_.!~*'()"), "aZ0-_.!~*'()");
        assert_eq!(encode_uri_component("a b&c=d"), "a%20b%26c%3Dd");
        // Non-ASCII encodes its UTF-8 bytes, not code points.
        assert_eq!(encode_uri_component("中"), "%E4%B8%AD");
    }

    #[test]
    fn decode_uri_component_is_inverse_and_fallible() {
        assert_eq!(decode_uri_component("%E4%B8%AD").as_deref(), Ok("中"));
        assert!(decode_uri_component("%E4%B8").is_err());
        assert!(decode_uri_component("%zz").is_err());
    }

    #[test]
    fn unescape_reads_utf8_bytes_as_latin1() {
        // `unescape(encodeURIComponent(s))` = s's UTF-8 bytes, one char each.
        assert_eq!(unescape("%E4%B8%AD").chars().count(), 3);
        assert_eq!(unescape("%u0041%41"), "AA");
        assert_eq!(unescape("100%"), "100%");
    }

    #[test]
    fn escape_is_the_legacy_global() {
        assert_eq!(escape("aZ09@*_+-./"), "aZ09@*_+-./");
        assert_eq!(escape(" "), "%20");
        assert_eq!(escape("中"), "%u4E2D");
    }
}
