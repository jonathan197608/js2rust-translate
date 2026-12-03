//! JSDoc text utilities: locating the block that belongs to a declaration and
//! reading its `@param` / `@returns` / `@typedef` payloads. Pure move out of
//! `sv_typing.rs` (Q1b-1); behaviour frozen.

use std::collections::BTreeMap;

use super::{engine, typing};

/// JSDoc block immediately preceding `end` (skipping whitespace only).
pub(crate) fn doc_ends_at(src: &str, end: usize) -> Option<&str> {
    let head = src[..end].trim_end();
    let body = head.strip_suffix("*/")?;
    let open = body.rfind("/*")?;
    let block = &head[open..];
    block.starts_with("/**").then_some(block)
}

/// JSDoc block belonging to the declaration that starts at `start`.
///
/// oxc's `Function` span starts at `function`, so `export async function f`
/// hides the doc behind two keywords. When the immediately-preceding text is
/// not a doc end, we rewind to the line start — but only if everything between
/// is `[A-Za-z0-9_$]`/whitespace (`export`, `default`, `async`), never across
/// punctuation, so a doc can't leak from an earlier statement on the same line.
///
/// Byte offsets may land next to multi-byte UTF-8 (the corpus has Chinese
/// comments), so every slice is guarded by `is_char_boundary`.
pub(crate) fn jsdoc_before(src: &str, start: u32) -> Option<&str> {
    let mut pos = (start as usize).min(src.len());
    while pos > 0 && !src.is_char_boundary(pos) {
        pos -= 1;
    }
    if let Some(block) = doc_ends_at(src, pos) {
        return Some(block);
    }
    let line_start = src[..pos].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let between = &src[line_start..pos];
    let only_keywords = !between.is_empty()
        && between
            .chars()
            .all(|c| c.is_whitespace() || c.is_ascii_alphanumeric() || c == '_' || c == '$');
    if only_keywords {
        return doc_ends_at(src, line_start);
    }
    None
}

/// Index of the `}` closing the brace that was opened just before `s`.
///
/// JSDoc type expressions nest: `{msg: string, result: {a: string, b: string}}`
/// is ONE arm. A plain `find('}')` stops at the inner brace, so the truncated
/// text looks like several union arms and a legal sentinel gets misclassified
/// as a variant defect.
pub(crate) fn closing_brace(s: &str) -> Option<usize> {
    let mut depth = 1usize;
    for (i, c) in s.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

pub(crate) fn jsdoc_params(block: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in block.lines() {
        let line = line.trim().trim_start_matches('*').trim();
        if let Some(rest) = line.strip_prefix("@param") {
            let rest = rest.trim_start();
            if let Some(rest_r) = rest.strip_prefix('{') {
                if let Some(close) = closing_brace(rest_r) {
                    let ty = rest_r[..close].trim().to_string();
                    let name = rest_r[close + 1..]
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .trim_start_matches('[')
                        .trim_end_matches(']')
                        .split('=')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if !name.is_empty() {
                        out.insert(name, ty);
                    }
                }
            }
        }
    }
    out
}

/// All `/** … */` blocks of a source file, in order.
pub(crate) fn jsdoc_blocks(src: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = src;
    while let Some(open) = rest.find("/**") {
        let body = &rest[open..];
        let Some(close) = body.find("*/") else { break };
        out.push(&body[..close + 2]);
        rest = &body[close + 2..];
    }
    out
}

/// A typedef block: `@typedef Name` + `@type {object}` + `@property {T} field`
/// (the corpus's type-dictionary form; Entity.js is one long dictionary).
/// Field types use the same reader as parameter docs.
pub(crate) fn jsdoc_typedefs(block: &str) -> Option<(String, Vec<(String, typing::Ty)>)> {
    let mut name: Option<String> = None;
    let mut props: Vec<(String, typing::Ty)> = Vec::new();
    for line in block.lines() {
        let line = line.trim().trim_start_matches('*').trim();
        if let Some(rest) = line.strip_prefix("@typedef") {
            let rest = rest.trim();
            // `@typedef {Object} Name` or `@typedef Name`.
            let n = if let Some(r) = rest.strip_prefix('{') {
                closing_brace(r)
                    .and_then(|c| r[c + 1..].split_whitespace().next().map(str::to_string))
            } else {
                rest.split_whitespace().next().map(str::to_string)
            };
            if let Some(n) = n {
                if !n.is_empty() {
                    name = Some(n);
                }
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("@property") {
            let rest = rest.trim();
            let Some(r) = rest.strip_prefix('{') else {
                continue;
            };
            let Some(close) = closing_brace(r) else {
                continue;
            };
            let ty_raw = r[..close].trim();
            let fname = r[close + 1..].split_whitespace().next().unwrap_or("");
            if fname.is_empty() {
                continue;
            }
            let ty = engine::jsdoc_ty(ty_raw);
            if !matches!(ty, typing::Ty::Unknown) {
                props.push((fname.to_string(), ty));
            }
        }
    }
    name.filter(|_| !props.is_empty()).map(|n| (n, props))
}

pub(crate) fn jsdoc_returns(block: &str) -> Option<String> {
    for line in block.lines() {
        let line = line.trim().trim_start_matches('*').trim();
        for key in ["@returns", "@return"] {
            if let Some(rest) = line.strip_prefix(key) {
                let rest = rest.trim_start();
                if let Some(r) = rest.strip_prefix('{') {
                    if let Some(close) = closing_brace(r) {
                        return Some(r[..close].trim().to_string());
                    }
                }
            }
        }
    }
    None
}
