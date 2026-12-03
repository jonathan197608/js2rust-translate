// Object.entries() loop lowering: pair patterns, entries argument probing, string-method usage check (private STRING_METHOD_NAMES). Moved verbatim from loop_stmt.rs.
use super::super::*;

/// P1.12 — the two names bound by a `const [a, b] = ...` pattern, or None
/// when the pattern is anything else (single identifier, object pattern,
/// holes, more than two elements).
pub(in crate::rust_translator::stmt) fn pair_pattern_names(
    left: &ForStatementLeft<'_>,
) -> Option<(String, String)> {
    let ForStatementLeft::VariableDeclaration(decl) = left else {
        return None;
    };
    if decl.declarations.len() != 1 {
        return None;
    }
    let BindingPattern::ArrayPattern(arr) = &decl.declarations[0].id else {
        return None;
    };
    if arr.elements.len() != 2 {
        return None;
    }
    let mut names = [String::new(), String::new()];
    for (i, el) in arr.elements.iter().enumerate() {
        let el = el.as_ref()?;
        let BindingPattern::BindingIdentifier(id) = el else {
            return None;
        };
        names[i] = id.name.to_string();
    }
    Some((names[0].clone(), names[1].clone()))
}

/// P1.12 — the single argument of `Object.entries(<arg>)`, or None when the
/// iterable is some other expression.
pub(in crate::rust_translator::stmt) fn object_entries_arg<'a>(
    right: &'a Expression<'a>,
) -> Option<&'a Expression<'a>> {
    let Expression::CallExpression(call) = right else {
        return None;
    };
    let Expression::StaticMemberExpression(m) = &call.callee else {
        return None;
    };
    let Expression::Identifier(obj) = &m.object else {
        return None;
    };
    if obj.name.as_str() != "Object" || m.property.name.as_str() != "entries" {
        return None;
    }
    if call.arguments.len() != 1 {
        return None;
    }
    call.arguments[0].as_expression()
}

/// String.prototype methods the Rust tier lowers. Used to decide how an
/// `Object.entries` value binding is shaped: a value the body only ever
/// uses through these (or `.length`) is bound as an owned `String`
/// extracted from the JSON leaf — that is what makes `path.trim()` /
/// `path.includes('/')` / `path.length` translate.
const STRING_METHOD_NAMES: &[&str] = &[
    "trim",
    "trimStart",
    "trimEnd",
    "includes",
    "startsWith",
    "endsWith",
    "indexOf",
    "lastIndexOf",
    "slice",
    "substring",
    "substr",
    "split",
    "replace",
    "replaceAll",
    "toLowerCase",
    "toUpperCase",
    "padStart",
    "padEnd",
    "charAt",
    "charCodeAt",
    "codePointAt",
    "repeat",
    "concat",
    "match",
    "search",
    "localeCompare",
    "normalize",
];

/// Does the loop body use `name` as a STRING (a String.prototype method call
/// or a `.length` read)? If so the `Object.entries` value binds as
/// `String`, otherwise as a `serde_json::Value`.
///
/// The rule is deliberately one-sided: any JSON-shaped use (comparison
/// against a JSON leaf, array `.some`, host-call argument) leaves the
/// binding as a `Value`, because the string-method set is unambiguous
/// while the reverse — deciding "is this Value a string" — is not.
pub(in crate::rust_translator::stmt) fn value_uses_string_methods(
    body: &Statement<'_>,
    name: &str,
) -> bool {
    use oxc::ast_visit::{Visit, walk};

    struct Scan<'a> {
        name: &'a str,
        found: bool,
    }
    impl<'a, 'b> Visit<'b> for Scan<'a> {
        fn visit_call_expression(&mut self, call: &CallExpression<'b>) {
            if !self.found {
                if let Expression::StaticMemberExpression(m) = &call.callee {
                    if let Expression::Identifier(recv) = &m.object {
                        if recv.name.as_str() == self.name
                            && STRING_METHOD_NAMES.contains(&m.property.name.as_str())
                        {
                            self.found = true;
                        }
                    }
                }
            }
            walk::walk_call_expression(self, call);
        }
        fn visit_static_member_expression(&mut self, m: &StaticMemberExpression<'b>) {
            if !self.found && m.property.name.as_str() == "length" {
                if let Expression::Identifier(recv) = &m.object {
                    if recv.name.as_str() == self.name {
                        self.found = true;
                    }
                }
            }
            walk::walk_static_member_expression(self, m);
        }
    }

    let mut scan = Scan { name, found: false };
    scan.visit_statement(body);
    scan.found
}

/// P1.12 — lower `for (const [k, v] of Object.entries(obj)) { ... }`.
///
/// ```text
/// {
///     let __entries = <obj>;
///     if let Some(__map) = __entries.as_object() {
///         for (__k, __v) in __map.iter() {
///             let mut k = __k.to_string();
///             let mut v = __v.clone();          // or as_str().unwrap_or("")
///             <body>
///         }
///     }
/// }
/// ```
///
/// The `__entries` local keeps the owned Value alive for the borrow that
/// `as_object()` and `iter()` hand out (a temporary would end at the end of
/// the `if let` scrutinee). `if let` — not `unwrap_or_default` — matches
/// the JS failure mode closely enough: the corpus only ever passes real
/// objects (a guard upstream establishes that), and a non-object simply
/// skips the loop instead of panicking.
#[allow(clippy::too_many_arguments)]
pub(in crate::rust_translator::stmt) fn translate_object_entries_loop(
    key_name: &str,
    val_name: &str,
    entries_arg: &Expression<'_>,
    body: &Statement<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    let arg = translate_expr(entries_arg, ctx, scope)?;
    // `as_object()` only exists on `serde_json::Value`: a source bound as a
    // plain string (or a Vec<Value>) has no key/value pairs to walk, so keep
    // the pre-existing "destructuring" rejection instead of emitting code
    // that will not compile.
    if !matches!(arg.ty, JsType::Json | JsType::Any | JsType::OptJson)
        && arg.json_leaf_truthy.is_none()
    {
        return Err(TranslateError::unsupported(
            "for_of_entries_source",
            format!("Object.entries source is {}", arg.ty.name()),
        ));
    }
    let src = crate::rust_translator::expr::json_object_source(&arg);
    let as_string = value_uses_string_methods(body, val_name);

    let mut out = String::new();
    // N22: a pending JS label binds the Rust label to the `for` keyword.
    // N24 rework: with no JS label the loop carries its generated Rust
    // label on the `for` itself (a bare continue/break in the body must be
    // labeled to diverge through a try's labeled block; resolving against
    // the for keeps continue = next entry, the JS semantics).
    let js_label = ctx.pending_loop_label.borrow_mut().take();
    let wrap_label = format!("__loop_{}", ctx.loop_counter.get());
    ctx.loop_counter.set(ctx.loop_counter.get() + 1);
    // The `for` header owns the label: js_label when the source named the
    // loop, else the generated wrap name (one label per loop — the
    // wrap-shell reuse that used to trip label shadowing is gone with it).
    let for_label = js_label.clone().unwrap_or_else(|| wrap_label.clone());
    let for_kw = format!("'{}: for (__k, __v) in __map.iter()", for_label);
    out.push_str(&format!(
        "    {{\n        let __entries = {src};\n        if let Some(__map) = __entries.as_object() {{\n            {for_kw} {{\n"
    ));
    let val_code = if as_string {
        "__v.as_str().unwrap_or(\"\").to_string()"
    } else {
        "__v.clone()"
    };
    // Unused-mut kill: the per-entry bindings need `mut` only when the loop
    // body reassigns or writes through them (the entries call is the decl
    // site — every body write sits after it).
    let key_kw = if ctx.js_mut_needed_at(key_name, entries_arg.span().start) {
        "let mut"
    } else {
        "let"
    };
    let val_kw = if ctx.js_mut_needed_at(val_name, entries_arg.span().start) {
        "let mut"
    } else {
        "let"
    };
    out.push_str(&format!(
        "                {key_kw} {} = __k.to_string();\n",
        ctx.rust_name(key_name)
    ));
    out.push_str(&format!(
        "                {val_kw} {} = {};\n",
        ctx.rust_name(val_name),
        val_code
    ));

    scope.push();
    scope.declare(key_name, VarKind::Str);
    scope.declare(
        val_name,
        if as_string {
            VarKind::Str
        } else {
            // The value binding is `__v.clone()` — an OWNED `Value`, not a
            // `&Value` loop element (CardJsonOwned keeps the chain builders
            // on the real `g(&root, ..)` borrow).
            VarKind::CardJsonOwned
        },
    );
    // N24c: the stack entry carries the same label the `for` header owns
    // (js_label when present, else the generated __loop_N) so a bare
    // break/continue in the body resolves against the entries loop itself.
    ctx.loop_stack.borrow_mut().push(Breakable::Loop {
        break_label: None,
        continue_label: None,
        js_label,
        rust_label: Some(for_label),
    });
    let mut inner = String::new();
    match body {
        Statement::BlockStatement(block) => {
            inner.push_str(&translate_stmt_seq(
                &block.body,
                ctx,
                scope,
                fields_literal,
            )?);
        }
        other => inner.push_str(&translate_stmt(other, ctx, scope, fields_literal)?),
    }
    scope.pop();
    ctx.loop_stack.borrow_mut().pop();

    for line in inner.lines() {
        let trimmed = line.strip_prefix("    ").unwrap_or(line);
        out.push_str("            ");
        out.push_str(trimmed);
        out.push('\n');
    }
    out.push_str("            }\n        }\n    }\n");
    // N24 rework: no wrap shell — the label sits on the `for` itself, so
    // `break '{label}` exits the entries loop and `continue '{label}` takes
    // the next entry (the JS semantics; the old shell was a re-collection
    // restart). The trailing unconditional `break` that made the shell
    // single-pass (clippy never_loop on every one) is gone too.
    Ok(out)
}
