//! Declaration lowering: object/array destructuring, var declarations, the
//! per-declarator dispatcher, `await load(..)` decls and save-input.
//! Pure move from stmt.rs; pub(super) items re-exported via stmt.rs
//! so the expr/stmt family keeps one namespace.
use super::*;

/// Translate `const {a, b} = <expr>` into a hidden Value binding plus one
/// `Value` local per field.
///
/// The initializer must translate to a JSON `Value` (a JSON-returning callee
/// like the shared-lib `updateOrderInfo` / `makeMultiStepOrderModification`,
/// which the corpus only ever declares — never translates). Each binding is
/// emitted as a `clone()`d `.get(field)` with a `Value::Null` fallback, so a
/// missing field reads as JS `undefined` (falsy, member access yields Null).
///
/// Rejected forms (not in the corpus): renamed bindings (`{a: x}`),
/// defaults (`{a = 1}`), rest (`{...rest}`), and non-JSON initializers.
pub(super) fn translate_object_destructure(
    op: &ObjectPattern<'_>,
    init: &Expression<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    decl_start: u32,
) -> Result<String, TranslateError> {
    let v = crate::rust_translator::expr::translate_expr(init, ctx, scope)?;
    // Only JSON-shaped sources have `get(..)` semantics matching JS property
    // reads. A projection struct is field-typed and would need per-field
    // struct access instead — not in the corpus, so reject it here.
    if !matches!(
        v.ty,
        JsType::Json | JsType::Any | JsType::JsonVec | JsType::OptJson
    ) {
        return Err(TranslateError::unsupported(
            "destructuring_decl",
            format!("initializer type: {}", v.ty.name()),
        ));
    }
    // The hidden source Value. Bind it so repeated `.get` calls do not
    // re-evaluate the initializer (the corpus calls a function here).
    //
    // A BARE-IDENTIFIER initializer is a local (route param / JSON.parse
    // binding) that JS keeps alive after the destructuring — routes_ab7e2
    // `const {operator, operator_name} = extra` reads `extra` again right
    // below. A move binding (`let _: Value = extra;`) consumes the local and
    // every later read fails E0382 (borrow of moved value). Bind a BORROW
    // instead: the per-field reads are `.get("f").cloned()` on `&Value`,
    // which works identically, and NLL ends the borrow at the last field
    // read so the source local stays fully usable afterwards.
    //
    // Every other initializer is an expression whose value nothing else can
    // reference (host/helper call results, from_str(..) temporaries) — keep
    // the move binding. NOT `&` for those: the `.await?` call form
    // (routes_0096f `host.run_fn_dyn(..).await?`) would drop its temporary
    // before the borrow (lifetime extension does not propagate through `?`).
    let src = format!("__destructure_src_{}", op.span.start);
    let init_is_local_ident = matches!(init, Expression::Identifier(_))
        && v.code
            .chars()
            .next()
            .is_some_and(|c| c.is_alphabetic() || c == '_')
        && v.code.chars().all(|c| c.is_alphanumeric() || c == '_');
    let mut out = if init_is_local_ident {
        format!("    let {}: &serde_json::Value = &{};\n", src, v.code)
    } else {
        format!(
            "    let {}: serde_json::Value = {};\n",
            src,
            crate::rust_translator::expr::unwrap_outer_parens(&v.code)
        )
    };

    for bp in &op.properties {
        let field = match &bp.key {
            PropertyKey::StaticIdentifier(id) => id.name.to_string(),
            PropertyKey::StringLiteral(s) => s.value.to_string(),
            _ => {
                return Err(TranslateError::unsupported(
                    "destructuring_decl",
                    "computed property key",
                ));
            }
        };
        // Shorthand `{a}` binds `a`; `{a: x}` renames (unsupported here), and
        // a nested pattern / default lands in the non-identifier arm.
        let binding = match &bp.value {
            BindingPattern::BindingIdentifier(id) => id.name.to_string(),
            _ => {
                return Err(TranslateError::unsupported(
                    "destructuring_decl",
                    "nested pattern or default in object pattern",
                ));
            }
        };
        if binding != field {
            return Err(TranslateError::unsupported(
                "destructuring_decl",
                format!("renamed binding `{}: {}`", field, binding),
            ));
        }
        scope.declare(&binding, VarKind::JsonValue);
        // Unused-mut kill: the slot needs `mut` only when the body reassigns
        // or writes through it (`js_mut_needed` — reassignment scan + the
        // member-write hint set).
        let kw = if ctx.js_mut_needed_at(&binding, decl_start) {
            "let mut"
        } else {
            "let"
        };
        out.push_str(&format!(
            "    {kw} {}: serde_json::Value = {}.get(\"{}\").cloned().unwrap_or(serde_json::Value::Null);\n",
            ctx.rust_name(&binding),
            src,
            field
        ));
    }
    Ok(out)
}

pub(super) fn translate_var_decl(
    decl: &VariableDeclaration<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    // `let onceChanged = false, monthlyChanged = false;` — each declarator
    // lowers to its own `let` binding, exactly as if they were separate
    // statements (JS declaration order is preserved).
    let mut out = String::new();
    for d in &decl.declarations {
        let text = translate_declarator(d, decl.kind, ctx, scope, fields_literal)?;
        out.push_str(&strip_dead_init(d, &text, ctx).unwrap_or(text));
        // N24: a regex literal binding that drives `.exec(..)` (routes/118
        // `let spanStartPattern = /.../g;`) carries an accompanied JS
        // `lastIndex` cursor — emit the mutable i64 local right after the
        // binding. `X.lastIndex` reads/writes map to it (see
        // `try_translate_exec_while` and the member intercept in expr.rs).
        if let (Some(name), Some(Expression::RegExpLiteral(_))) =
            (d.id.get_identifier_name(), d.init.as_ref())
        {
            if ctx.regex_exec_receivers.borrow().contains(name.as_str()) {
                let rust = ctx.rust_name(name.as_str());
                // N42: a cursor whose JS first op is a WRITE
                // (`RE.lastIndex = i;` before exec) has no readable initial
                // value — emit a bare declaration (rustc proves the write
                // precedes every read) instead of a dead `= 0` assignment.
                if ctx.regex_li_write_first.borrow().contains(name.as_str()) {
                    out.push_str(&format!("    let mut {rust}_li: i64;\n"));
                } else {
                    out.push_str(&format!("    let mut {rust}_li: i64 = 0;\n"));
                }
            }
        }
    }
    Ok(out)
}

/// N49: 死合成初值消除 —— JS `let x = <字面量>` 的初值若在每个读到它的路径上
/// 都已被覆盖（`dead_init_decls` 的支配性证明，且初值本身无副作用/无读取价值），
/// 发成 `let (mut) x: T;` 而不是 `let (mut) x: T = <初值>;`——消掉 clippy 的
/// `unused_assignments`（这个初值 JS 从未观测到）。
///
/// 仅做**文本收紧**（类型与绑定 kind 都沿用原发射，故不会影响下游类型推断）：
/// 传输文本必须严格是单行 `let [mut] <name>: <ty> = <init>;`，任何不符即
/// 原样返回（零风险回退）。mut 关键字取自支配性证明的 mut 结论（每条路径
/// 只初始化一次 → 普通 `let`）。
fn strip_dead_init(d: &VariableDeclarator<'_>, text: &str, ctx: &RouteCtx) -> Option<String> {
    let name = d.id.get_identifier_name()?;
    let with_mut = ctx.dead_init_decls.borrow().get(name.as_str()).copied()?;
    let stripped = strip_dead_init_with_mut(text, name.as_str(), ctx, Some(with_mut));
    (stripped != text).then_some(stripped)
}

/// N48a-2 twin of [`strip_dead_init`]: same single-line text surgery, but
/// the mut verdict comes from the caller (`fold_init_decls` for foldable
/// names — the dead map has no entry for those by construction). A shape
/// mismatch returns the ORIGINAL text (never a half-stripped line).
fn strip_dead_init_with_mut(
    text: &str,
    name: &str,
    ctx: &RouteCtx,
    with_mut: Option<bool>,
) -> String {
    let Some(kw) = with_mut.map(|m| if m { "let mut" } else { "let" }) else {
        return text.to_string();
    };
    let t = text.trim_end();
    let Some(t) = t.strip_suffix(';') else {
        return text.to_string();
    };
    if t.contains('\n') {
        return text.to_string();
    }
    let Some((head, _init)) = t.rsplit_once(" = ") else {
        return text.to_string();
    };
    let head = head.trim_start();
    let Some(rest) = head
        .strip_prefix("let mut ")
        .or_else(|| head.strip_prefix("let "))
    else {
        return text.to_string();
    };
    let rust = ctx.rust_name(name);
    if !rest.starts_with(&format!("{rust}: ")) {
        return text.to_string();
    }
    format!("    {kw} {rest};\n")
}

/// `let [a, b] = <list>` — array destructuring into one local per slot.
///
/// Two source shapes are supported, matching the corpus:
/// - `Vec<String>` (`validDate.split("-").map(..)`) — each slot is
///   `Option<String>` (a short list yields None, i.e. JS `undefined`).
/// - a dynamic JSON array (a helper returning an array of mixed values) —
///   each slot is a `serde_json::Value` with `Value::Null` for a missing slot.
///
/// Elisions (`let [, b] = xs`) are skipped. Nested patterns are rejected.
pub(super) fn translate_array_destructure(
    ap: &ArrayPattern<'_>,
    init: &Expression<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
) -> Result<String, TranslateError> {
    let v = crate::rust_translator::expr::translate_expr(init, ctx, scope)?;
    let src = format!("__destructure_list_{}", ap.span.start);
    let mut out = String::new();
    match v.ty {
        JsType::VecStr | JsType::StrSet => {
            out.push_str(&format!(
                "    let {src}: Vec<String> = {};\n",
                crate::rust_translator::expr::unwrap_outer_parens(&v.code)
            ));
            for (i, el) in ap.elements.iter().enumerate() {
                let Some(pat) = el else { continue };
                let name = pat
                    .get_identifier_name()
                    .ok_or_else(|| {
                        TranslateError::unsupported(
                            "destructuring_decl",
                            "array destructuring: nested pattern",
                        )
                    })?
                    .to_string();
                out.push_str(&format!(
                    "    let {}: Option<String> = {src}.{}.cloned();\n",
                    ctx.rust_name(&name),
                    crate::rust_translator::expr::vec_index_access(i as i64)
                ));
                scope.declare(&name, VarKind::OptStr);
            }
        }
        // N19/G2: a static NUMBER array (`let [start, end] = xs` where the
        // source is a `number[]` — routes/完成身份实名.js). Each slot binds
        // an `i64`; a missing slot is 0 (the corpus reads the slots
        // numerically).
        JsType::NumArr => {
            out.push_str(&format!(
                "    let {src}: Vec<i64> = {}.to_vec();\n",
                crate::rust_translator::expr::method_recv(&v.code)
            ));
            for (i, el) in ap.elements.iter().enumerate() {
                let Some(pat) = el else { continue };
                let name = pat
                    .get_identifier_name()
                    .ok_or_else(|| {
                        TranslateError::unsupported(
                            "destructuring_decl",
                            "array destructuring: nested pattern",
                        )
                    })?
                    .to_string();
                out.push_str(&format!(
                    "    let {}: i64 = {src}.{}.copied().unwrap_or(0);\n",
                    ctx.rust_name(&name),
                    crate::rust_translator::expr::vec_index_access(i as i64)
                ));
                scope.declare(&name, VarKind::Num);
            }
        }
        JsType::Json | JsType::Any | JsType::JsonVec | JsType::OptJson => {
            // Normalise every source shape to one owned `Value` holding an
            // array, so the per-slot read has a single form.
            let init_code = match v.ty {
                JsType::JsonVec => format!("serde_json::Value::Array({})", v.code),
                JsType::OptJson => format!("{}.unwrap_or(serde_json::Value::Null)", v.code),
                _ => v.code.clone(),
            };
            out.push_str(&format!(
                "    let {src}: serde_json::Value = {init_code};\n"
            ));
            for (i, el) in ap.elements.iter().enumerate() {
                let Some(pat) = el else { continue };
                let name = pat
                    .get_identifier_name()
                    .ok_or_else(|| {
                        TranslateError::unsupported(
                            "destructuring_decl",
                            "array destructuring: nested pattern",
                        )
                    })?
                    .to_string();
                out.push_str(&format!(
                    "    let {}: serde_json::Value = {src}.get({i}).cloned().unwrap_or(serde_json::Value::Null);\n",
                    ctx.rust_name(&name)
                ));
                scope.declare(&name, VarKind::JsonValue);
            }
        }
        other => {
            return Err(TranslateError::unsupported(
                "destructuring_decl",
                format!("array destructuring from {}", other.name()),
            ));
        }
    }
    Ok(out)
}

/// Batch3.5 alias write-through: after a variable decl is emitted, register
/// the concrete write-back for a confirmed write-alias — `const item =
/// currentLogisticsConfig[i]` whose body mutates `item` is a JS reference
/// alias; the translated decl CLONES the element, so the write emitters
/// must append `currentLogisticsConfig[i] = item.clone();` after every
/// alias write or the mutation vanishes (routes/178 配比字段、ai_gen
/// complexTypeEmptyFilter 的 NULL 键清洗). The body pre-scan produced the
/// alias->source pairs ([`RouteCtx::alias_write_pairs`]); this runs at decl
/// emission where the scope is live, so the source's VarKind (Vec vs Value)
/// and the index expression's code (a loop variable rides the scope) can be
/// resolved once and stored.
pub(super) fn register_alias_writeback_decl(
    decl: &oxc::ast::ast::VariableDeclaration<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<(), TranslateError> {
    use oxc::ast::ast::Expression;
    for d in &decl.declarations {
        let Some(alias) = d.id.get_identifier_name() else {
            continue;
        };
        let Some(source_js) = ctx.alias_write_pairs.borrow().get(alias.as_str()).cloned() else {
            continue;
        };
        let Some(Expression::ComputedMemberExpression(m)) = &d.init else {
            continue;
        };
        let Expression::Identifier(src) = &m.object else {
            continue;
        };
        if src.name.as_str() != source_js {
            continue;
        }
        let src_kind = scope.lookup(source_js.as_str());
        let kind = match src_kind {
            Some(VarKind::JsonVec) => crate::rust_translator::env::AliasKeyKind::Num,
            Some(VarKind::JsonValue) | Some(VarKind::Extra) => {
                // Value slot: numeric index via Index<usize>, string key via
                // Index<&str> — decided by the index expression's type.
                match crate::rust_translator::expr::translate_expr(&m.expression, ctx, scope)? {
                    v if matches!(v.ty, JsType::Num) => {
                        crate::rust_translator::env::AliasKeyKind::Num
                    }
                    v if matches!(v.ty, JsType::Str) => {
                        crate::rust_translator::env::AliasKeyKind::Str
                    }
                    _ => continue, // 保守：其余键形态不注册（行为同修复前）
                }
            }
            _ => continue, // CardJson（借用引用）等：源槽不可赋值，不注册
        };
        // For the Vec path the index expression is re-translated above only
        // in the Value arm; the Vec arm needs its own translation.
        let idx_code = match kind {
            crate::rust_translator::env::AliasKeyKind::Num
            | crate::rust_translator::env::AliasKeyKind::Str => {
                crate::rust_translator::expr::translate_expr(&m.expression, ctx, scope)?.code
            }
        };
        ctx.alias_writebacks.borrow_mut().insert(
            ctx.rust_name(alias.as_str()),
            (ctx.rust_name(source_js.as_str()), idx_code, kind),
        );
    }
    Ok(())
}

/// Batch3.5: the alias slot write-back statement for one member-write root
/// (`source[idx] = alias.clone();`), empty when the root is not a
/// registered write-alias. The write emitters (member assign / delete)
/// append it right after their own statement so the source slot sees the
/// mutation — JS bound the alias by reference.
pub(crate) fn alias_writeback_stmt(root_js: &str, ctx: &RouteCtx) -> String {
    let alias_rust = ctx.rust_name(root_js);
    let Some((source, idx, kind)) = ctx.alias_writebacks.borrow().get(&alias_rust).cloned() else {
        return String::new();
    };
    let slot = match kind {
        // `Value` accepts Index<usize> (arrays) / Index<&str> (string keys)
        // and `Vec<Value>` takes Index<usize> — a literal key embeds bare
        // (`["配送信息"]`), a String local rides Index<&String> (`[&k]` —
        // borrowed: the write-back may run many times and the key is read
        // after). `.as_str()` is NOT spelled: `str::as_str` is unstable.
        crate::rust_translator::env::AliasKeyKind::Num => format!("{source}[({idx}) as usize]"),
        crate::rust_translator::env::AliasKeyKind::Str => {
            let key = if idx.trim_start().starts_with('"') {
                idx
            } else {
                format!("&{idx}")
            };
            format!("{source}[{key}]")
        }
    };
    format!("{slot} = {alias_rust}.clone();")
}

/// Batch3.5: append the alias slot write-back (if any) to a translated
/// member-assign statement (the `    x[..] = v;` line form).
pub(crate) fn append_alias_writeback(code: &mut String, root_js: &str, ctx: &RouteCtx) {
    let stmt = alias_writeback_stmt(root_js, ctx);
    if !stmt.is_empty() {
        code.push_str(&format!("    {stmt}\n"));
    }
}

/// Translate one declarator (`name = init`) of a variable declaration.
pub(super) fn translate_declarator(
    d: &VariableDeclarator<'_>,
    kind: oxc::ast::ast::VariableDeclarationKind,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    // Object destructuring from a JSON-returning callee:
    //   `const {input, modifyContent} = updateOrderInfo(order, extra);`
    // Lowering: bind the whole call result to a hidden `Value` local, then
    // bind each named field through `.get(..)` on it. The helper's fields are
    // a mix of arrays and objects, so each local is a `serde_json::Value`
    // (the dynamic-JSON walker handles access downstream).
    if let Some(init_expr) = &d.init {
        if let BindingPattern::ObjectPattern(op) = &d.id {
            return translate_object_destructure(op, init_expr, ctx, scope, d.span.start);
        }
        if let BindingPattern::ArrayPattern(ap) = &d.id {
            return translate_array_destructure(ap, init_expr, ctx, scope);
        }
    }

    let name =
        d.id.get_identifier_name()
            .ok_or_else(|| TranslateError::unsupported("destructuring_decl", "var decl pattern"))?
            .to_string();

    // Unused-mut kill: the span-aware mut gate — every decl in this fn keys
    // its `mut` off "is there a write AT-or-AFTER this declaration?"
    let decl_start = d.span.start;

    let init = d.init.as_ref();
    // JS `var` and `let` both bind a REASSIGNABLE name; only `const` does not.
    // The Rust binding must therefore be `mut` for the first two, or a later
    // `x = ...` is E0384 (`var province` / `var city` in func/user_trans.js,
    // reassigned inside the `for (const city_obj of ...)` loop). `mut` on a
    // binding nobody reassigns is harmless: the generated module tree is
    // expanded by `bridge!` under `#[allow(unused, ...)]`.
    let is_mut_decl = matches!(
        kind,
        VariableDeclarationKind::Let | VariableDeclarationKind::Var
    ) || ctx.date_set_roots.borrow().contains(&name)
        || ctx.eval_mut_hints.borrow().contains(&name);

    // `let x;` without init — JS undefined, later assigned.
    // Map to `let mut x: Option<String> = None;` — the most common
    // pattern in the corpus (already_order, outBound, etc).
    // L7: if the pre-scan proved every later assignment is a numeric
    // literal, bind as `let mut x: i64 = 0` instead — the var holds
    // numbers at runtime and downstream Num arithmetic must stay numeric.
    if init.is_none() {
        return decl_no_init(&name, ctx, scope, decl_start);
    }

    let init = init.unwrap();

    // P3-3c-2 (ident payloads): a local that feeds a flipped transport
    // row's payload slot (`const params = {..}; await golang(name, params)`).
    // The whole-literal claim binds the artifact's own struct — everything
    // else is a classified rejection (the flip's iteration classes), never
    // a Value bridge.
    if let Some(row_js) = ctx.transport_payload_row_of(&name) {
        return decl_transport_payload(init, &name, &row_js, ctx, scope, decl_start);
    }

    // P1.8 (N11a): `const template = new TemplateFunc()` INSIDE a nested fn.
    // The builder instance is stateless and every method it exposes is
    // inlined at the call site (see `translate_template_method`), so the
    // declarator emits nothing and binds nothing — the name resolves through
    // `ctx.template_vars` (collected program-wide by `scan_template_vars`).
    // Without this arm the initializer reaches `translate_expr` and dies as
    // `expr_new` (routes/11 `saveFee`, routes/91).
    if let Expression::NewExpression(ne) = init {
        if ne.arguments.is_empty() {
            if let Expression::Identifier(callee) = &ne.callee {
                if crate::template_builder::active()
                    .map(|b| b.is_ctor(callee.name.as_str()))
                    .unwrap_or(false)
                {
                    return Ok(String::new());
                }
            }
        }
    }

    // N12: future lists (`await Promise.all(X)` consumers). Two shapes:
    // `const X = []` — an empty vec the pushes fill with boxed futures; and
    // `const X = <recv>.map(cb)` whose callback body is a single async-fn
    // call — collected directly. Both bind as plain Vec<_> (inference
    // unifies the element futures; `Promise.all` is generic over them).
    if ctx.future_list_hints.borrow().contains(&name) {
        if let Expression::ArrayExpression(arr) = init {
            if arr.elements.is_empty() {
                scope.declare(&name, VarKind::JsonVec);
                // `mut` when the pushes really happen (the reassignment
                // scan collects push receivers) — a future list only read
                // back by `Promise.all` stays a plain `let`.
                let kw = if ctx.js_mut_needed_at(&name, decl_start) {
                    "let mut"
                } else {
                    "let"
                };
                return Ok(format!("    {kw} {} = Vec::new();\n", ctx.rust_name(&name)));
            }
        }
        if let Expression::CallExpression(mc) = init {
            if let Expression::StaticMemberExpression(mm) = &mc.callee {
                if mm.property.name.as_str() == "map" {
                    return translate_future_map_decl(&name, mc, mm, ctx, scope, decl_start);
                }
            }
        }
    }

    // `let x = null;` — JS null, later assigned inside a forEach callback
    // (151.js `let status = null` then `status = subItem.value`). Map to
    // the same `Option<String>` local so later OptStr assignments compile.
    //
    // The hint order mirrors the `let x;` arm above: a later numeric
    // assignment wins first, then a JSON host-call assignment (a
    // `serde_json::Value` local — `addGpsAddress` in create_order.js does
    // `let resp = null; try { resp = await golang("faceid.gps", ...) }`
    // then `resp?.["lng"]`), and only then an array-shaped assignment.
    // The array hint is checked LAST on purpose: `scan_null_arr_hints`
    // treats every `x = await <call>` as possibly-array, so it would
    // otherwise claim the JSON host-call case and bind a `Vec<Value>`,
    // leaving `resp?.["lng"]` with no path (`member_on_json_vec`).
    // L7-null: when the pre-scan saw an ARRAY assignment later, bind as
    // `Vec<serde_json::Value>` instead (control_remove_blacklist.js
    // `let custCodes = null; ... custCodes = [custCode] / await func019()`).
    if let Expression::NullLiteral(_) = init {
        return decl_null_init(&name, ctx, scope, decl_start);
    }

    // R1 conflict fallback (see `scan_json_var_hints`): a `let x = <plain
    // value>` that the pre-saw reassignments turn into a JSON holder binds
    // `serde_json::Value` here, with the narrow initializer serialized.
    // Await/call/object initializers are excluded — their dedicated typed
    // paths below already bind the right shape (load projections, M2-5
    // typed locals, JsonTextLocal).
    // N24: an EMPTY array literal reassigns to JSON downstream (tylhxyList)
    // — it goes through the serialize path here (to_value([]) == []); a
    // non-empty literal is a real list and keeps its dedicated paths.
    let nonempty_arr = matches!(init, Expression::ArrayExpression(arr) if !arr.elements.is_empty());
    if ctx.json_var_hints.borrow().contains(&name)
        && !matches!(
            init,
            Expression::AwaitExpression(_)
                | Expression::CallExpression(_)
                | Expression::ObjectExpression(_)
        )
        && !nonempty_arr
    {
        return decl_json_var_fallback(init, &name, ctx, scope, decl_start);
    }

    // Special case: `const name = async () => await <expr>` — IIFE pattern.
    // The corpus uses `const isSaved = async () => await save(code, ...)`
    // then `await isSaved()`. We inline the arrow body directly: the
    // variable holds the result type, and `await name()` resolves to
    // the variable value (handled in translate_await_expr).
    if let Expression::ArrowFunctionExpression(arrow) = init {
        if arrow.r#async && arrow.params.items.is_empty() {
            return translate_async_iife_decl(&name, arrow, ctx, scope, decl_start);
        }
    }

    // Special case: an `[inline_libraries]` `field_extract` call — inlines a
    // shared-library helper that pulls N fields out of one JSON argument and
    // binds them as separate locals. `<var>.<suffix>` member accesses are
    // resolved in finish_chain via VarKind::Operator.
    if let Expression::CallExpression(call) = init {
        if let Expression::Identifier(id) = &call.callee {
            if let Some(spec) = crate::inline_libraries::field_extract(id.name.as_str()) {
                return translate_field_extract(&name, call, spec, ctx, scope, decl_start);
            }
        }
    }

    // Special case: `const <literal_const> = {...}` — a local copy of the
    // module-level constant a `pair_split` mapping inlines. Serialize the
    // object literal to JSON text and bind it as a `&str` local; the host call
    // passes it straight through. CONST-only: a mutable `let` binding that
    // merely shares the constant's name is an unrelated local (N27
    // create_workbench531 `let fieldMapping = {..}` iterated by for-in —
    // the `&str` collapse broke the loop).
    if !is_mut_decl && crate::host_table::is_literal_const(&name) {
        if let Expression::ObjectExpression(_) = init {
            let json = crate::rust_translator::expr::static_json_literal(init, ctx)?;
            scope.declare(&name, VarKind::JsonTextLocal);
            return Ok(format!(
                "    let {}: &str = {};\n",
                ctx.rust_name(&name),
                rust_string_lit(&json)
            ));
        }
    }

    // Special case: a `pair_split` call in a var-decl — the host returns an
    // object that splits into one local per configured part. Member accesses
    // on the JS variable are resolved in finish_chain via VarKind::SplitPair.
    if let Expression::CallExpression(call) = init {
        if let Expression::Identifier(id) = &call.callee {
            if let Some(m) = crate::host_table::call_mapping(id.name.as_str()) {
                if m.kind == crate::host_table::CallKind::PairSplit {
                    let v = translate_expr(init, ctx, scope)?;
                    // Both branches of the original `is_mut_decl` ternary were
                    // `"let mut"` (the split locals are reassembled by side
                    // effect), so this is a plain constant.
                    let mut out = String::new();
                    // Unused-mut kill: the split locals are written back only
                    // through the `x.<part>["k"] = ..` member-assign path
                    // (assign.rs redirects it to the `<x><suffix>` local) —
                    // that write roots at the JS name, so the span-aware gate
                    // decides. Split-only readers bind plain `let`s.
                    // Per-part refinement: `x.<field>.push/unshift(..)` writes
                    // the EXTRACTED `<x><suffix>` local directly (no
                    // assignment root at the JS name) — the part_writes table
                    // answers for that field alone, so a push on one part
                    // does not over-mute a read-only sibling part
                    // (routes/16af8 `modification.input.push(..)` vs the
                    // never-written `modifyContent` part).
                    let bare_mut = ctx.js_mut_needed_at(&name, decl_start);
                    // Unused-binding kill (SplitPair): emit a part local only
                    // when the JS actually touches that member — e.g.
                    // `modification.input.push(..)` uses `_input` while a never
                    // read `modifyContent` shouldn't bind `_modify_content`.
                    // Probe the whole file text for the member-access forms
                    // (dot / optional-dot / bracket-quote). Over-match (keeping
                    // a dead local) is the safe direction — under-match could
                    // drop a live read, so skip only under a definite miss.
                    // If NO part is touched, fall back to today's full emission
                    // (the host call still runs and its side effects survive).
                    let js_src = ctx.source;
                    let part_used = |key: &str| {
                        let probes = [
                            format!("{name}.{key}"),
                            format!("{name}?.{key}"),
                            format!("{name}[\"{key}\"]"),
                            format!("{name}['{key}']"),
                        ];
                        probes.iter().any(|p| js_src.contains(p.as_str()))
                    };
                    let used_parts: Vec<&crate::host_table::SplitPart> =
                        m.parts.iter().filter(|p| part_used(&p.key)).collect();
                    let emit_parts: Vec<&crate::host_table::SplitPart> = if used_parts.is_empty() {
                        m.parts.iter().collect()
                    } else {
                        used_parts
                    };
                    for part in emit_parts {
                        let local = format!("{}{}", ctx.rust_name(&name), part.suffix);
                        let split_kw = if bare_mut
                            || ctx.js_mut_needed_at_field(&name, part.key.as_str(), decl_start)
                        {
                            "let mut"
                        } else {
                            "let"
                        };
                        match part.kind {
                            crate::host_table::SplitKind::VecStr => out.push_str(&format!(
                                "    {split_kw} {local}: Vec<String> = {code}.get(\"{key}\").and_then(|v| v.as_array()).map_or(vec![], |a| a.iter().map(|s| s.as_str().unwrap_or(\"\").to_string()).collect());\n",
                                split_kw = split_kw, local = local, code = v.code, key = part.key
                            )),
                            crate::host_table::SplitKind::Json => out.push_str(&format!(
                                "    {split_kw} {local}: serde_json::Value = {code}.get(\"{key}\").cloned().unwrap_or(serde_json::Value::Null);\n",
                                split_kw = split_kw, local = local, code = v.code, key = part.key
                            )),
                        }
                    }
                    scope.declare(
                        &name,
                        VarKind::SplitPair {
                            lib: id.name.to_string(),
                        },
                    );
                    return Ok(out);
                }
            }
        }
    }

    // Special case: `const order = await load(code, fields)`
    if let Expression::AwaitExpression(aw) = init {
        if let Expression::CallExpression(call) = &aw.argument {
            if let Expression::Identifier(id) = &call.callee {
                if id.name.as_str() == "load" {
                    return translate_load_decl(&name, init, call, ctx, scope, fields_literal);
                }
            }
        }
    }

    // Special case: `const x = await save(code, input)` — boolean local.
    // (save returns Result<bool, _>; JS semantics: `res?.upsert_order_events
    // || false`. pushLog likewise returns bool.) H2 moved `save` into
    // `corpus_lib`, so the callee comes from `layer_call`, not a fixed name.
    if let Expression::AwaitExpression(aw) = init {
        if let Expression::CallExpression(call) = &aw.argument {
            if let Expression::Identifier(id) = &call.callee {
                if id.name.as_str() == "save" {
                    let input = crate::rust_translator::expr::save_input_value(call, ctx, scope)?;
                    scope.declare(&name, VarKind::Bool);
                    // str_ref_arg: the save input is a template/literal — a
                    // literal passes BARE (the old unconditional `&`
                    // re-borrowed the `&str` literal: clippy needless_borrow);
                    // an owned String expression keeps the borrow.
                    return Ok(format!(
                        "    let {}: bool = {};\n",
                        ctx.rust_name(&name),
                        crate::rust_translator::expr::fallible_call(
                            ctx,
                            crate::rust_translator::expr::layer_call(
                                "save",
                                &["code".to_string(), input.str_ref_arg()]
                            ),
                            crate::rust_translator::expr::CalleeErr::PlatformJson
                        )
                    ));
                }
            }
        }
    }

    // M2-5: general `let x = await <hostCall>(...)` — the awaited-call table
    // in expr.rs types each library fn. Locals bind per their JsType:
    // Bool -> bool, Num -> i64, OptStr -> Option<String>, Json ->
    // serde_json::Value (opaque; member access on it stays unsupported).
    // (save/pushLog keep their dedicated fast paths above; load has its
    // own projection path.)
    if let Expression::AwaitExpression(aw) = init {
        if let Expression::CallExpression(call) = &aw.argument {
            if let Some(decl) = decl_awaited_host_call(init, call, &name, ctx, scope, decl_start)? {
                return Ok(decl);
            }
        }
    }

    // General case: translate init, infer local type.
    // P1 boundary hook #1 (`let`/`const`/`var` initializer): L1 → L2.
    //
    // P1.5 `json_index_hints` hook: a local that is later indexed with a
    // RUNTIME key (`file_map[file_name]` — 数据暂存.js) must keep its JSON
    // provenance. An `extra.a.b` chain otherwise binds plain OptStr (the
    // Extra arm extracts the string leaf without a kept Value), and the
    // later dynamic index has no path (`member_on_non_projection_local`).
    // Re-derive the chain here and attach `json_leaf_truthy` so the binding
    // match below registers `VarKind::JsonLeaf` — the same mechanism
    // 83.js `order83FirstOrder` already uses.
    // P1.11 `member_write_hints`: a local that is later written THROUGH a
    // member key (`annex["下单参数"] = x`, `distributionInfo["GPS坐标"] = y`,
    // `tempObj["objectName"] = ...`). The default declarator binding takes
    // the STRING LEAF out of the JSON chain, and that binding has no setter
    // — the write then reports `assign_member_root_kind`. Bind the cloned
    // sub-VALUE instead, which the JSON-chain assignment path accepts as a
    // root.
    //
    // The JS object is shared by reference; here the value is a copy (the
    // helper parameters already arrive as `Dynamic` -> owned `Value`, see
    // §15.22 遗留①), so this keeps writes local instead of propagating
    // them back into the container.
    // N21 `json_slot_hints` hook: an ARRAY-LITERAL initializer for a name
    // the body treats as a dynamic JSON container (`let lastMyselfTags = []`
    // then `lastMyselfTags = myselfTags` where myselfTags is a JSON value,
    // routes/182). The default `[]` binding is a string vec; the slot must
    // be a serde_json::Value so the JSON-shaped reassignments compile.
    // N20 precedence: a name already claimed by `json_vec_hints` keeps the
    // typed `Vec<Value>` binding — retyping it to an opaque Value slot
    // changes the static receiver type of its array methods (routes/11
    // `x = x.concat(..)` went from the (JsonVec, OptList) arm to an
    // unsupported Json receiver).
    if ctx.json_slot_hints.borrow().contains(&name) && !ctx.json_vec_hints.borrow().contains(&name)
    {
        if let Expression::ArrayExpression(arr) = init {
            // N26 regression guard: a NON-EMPTY all-string array literal
            // (`const nodes = ['master', ...]` iterated by for-of) keeps the
            // typed VecStr binding — the for-of hint must not retype it to a
            // Value slot (the loop variable would become a JSON value and
            // `orderData[node]` lose its string key). An EMPTY literal keeps
            // the Value binding (routes/182's reassignments).
            if arr.elements.is_empty() || !array_literal_is_all_strings(arr) {
                let value = crate::rust_translator::expr::json_array_value(arr, ctx, scope)?;
                scope.declare(&name, VarKind::JsonValue);
                let kw = if ctx.js_mut_needed_at(&name, decl_start) {
                    "let mut"
                } else {
                    "let"
                };
                return Ok(format!(
                    "    {kw} {}: serde_json::Value = {};\n",
                    ctx.rust_name(&name),
                    crate::rust_translator::expr::unwrap_outer_parens(&value.code)
                ));
            }
        }
    }

    // N20 `json_map_hints` hook: `let x = new Map()` whose `.set` stores
    // JSON values — bind as `Vec<(String, serde_json::Value)>` (routes/49
    // lastOrderMap). The default Map binding is `Vec<(String, String)>`.
    if ctx.json_map_hints.borrow().contains(&name) {
        if let Expression::NewExpression(ne) = init {
            if ne.arguments.is_empty() {
                if let Expression::Identifier(callee) = &ne.callee {
                    if callee.name.as_str() == "Map" {
                        scope.declare(&name, VarKind::JsonMap);
                        // `mut` when the body actually `.set`s (the
                        // reassignment scan collects `set` receivers).
                        let kw = if ctx.js_mut_needed_at(&name, decl_start) {
                            "let mut"
                        } else {
                            "let"
                        };
                        return Ok(format!(
                            "    {kw} {}: Vec<(String, serde_json::Value)> = Vec::new();\n",
                            ctx.rust_name(&name)
                        ));
                    }
                }
            }
        }
    }
    if ctx.member_write_hints.borrow().contains(&name)
        || ctx.json_slot_hints.borrow().contains(&name)
    {
        let v = crate::rust_translator::defer::resolve_expr_owned(init, ctx, scope)?;
        let owned = match v.ty {
            // Already a `serde_json::Value` expression. A bare LOCAL must be
            // cloned — the source is still read afterwards
            // (`routes/80数据更新.js` binds `let ZDOrderData = data` and
            // keeps using `data`). A fresh expression (an object literal
            // lowered to `serde_json::json!({...})`, or a keep-chain that
            // already ends in `.cloned()`) is owned as-is; cloning it would
            // only add a pointless deep copy.
            JsType::Json => {
                let is_local = v
                    .code
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                    && v.code
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_');
                Some(if is_local {
                    format!("{}.clone()", v.code)
                } else {
                    v.code.clone()
                })
            }
            JsType::OptJson => Some(format!("{}.unwrap_or(serde_json::Value::Null)", v.code)),
            // String-leaf extraction that still remembers the kept Value
            // chain — that chain IS the owned-Value expression.
            _ => v.json_leaf_truthy.clone(),
        };
        if let Some(expr) = owned {
            scope.declare(&name, VarKind::JsonValue);
            // `mut` for the write-through (member_write_hints) and any plain
            // reassignment after this decl — the span-aware combined gate.
            let kw = if ctx.js_mut_needed_at(&name, decl_start) {
                "let mut"
            } else {
                "let"
            };
            return Ok(format!(
                "    {kw} {}: serde_json::Value = {};\n",
                ctx.rust_name(&name),
                crate::rust_translator::expr::unwrap_outer_parens(&expr)
            ));
        }
    }

    // P2 hook #8: an array literal that cannot lower to `Vec<String>` binds
    // a dynamic `Vec<serde_json::Value>` instead (see `scan_json_arr_hints`).
    // Handled before the general expression path so the literal never reaches
    // the `array_element_type` rejection.
    if ctx.json_arr_hints.borrow().contains(&name) {
        if let Expression::ArrayExpression(arr) = init {
            if !array_literal_is_all_strings(arr) {
                let value = crate::rust_translator::expr::json_array_value(arr, ctx, scope)?;
                scope.declare(&name, VarKind::JsonValue);
                let kw = if ctx.js_mut_needed_at(&name, decl_start) {
                    "let mut"
                } else {
                    "let"
                };
                return Ok(format!(
                    "    {kw} {}: serde_json::Value = {};\n",
                    ctx.rust_name(&name),
                    crate::rust_translator::expr::unwrap_outer_parens(&value.code)
                ));
            }
        }
    }

    let v = if ctx.json_index_hints.borrow().contains(&name)
        && crate::rust_translator::expr::member_chain_root_links(init)
            .is_some_and(|(root, _)| matches!(scope.lookup(&root), Some(VarKind::Extra)))
    {
        let (root, links) = crate::rust_translator::expr::member_chain_root_links(init)
            .expect("chain shape checked above");
        let keep = crate::rust_translator::expr::build_json_value_chain_keep(&root, &links);
        JsValue::new(
            crate::rust_translator::expr::build_json_value_chain(&root, &links, ctx.in_lib.get()),
            JsType::OptStr,
        )
        .with_json_leaf_truthy(format!(
            "{}.unwrap_or(serde_json::Value::Null)",
            crate::rust_translator::expr::method_recv(&keep)
        ))
    } else {
        crate::rust_translator::defer::resolve_expr_owned(init, ctx, scope)?
    };
    // Unused-mut kill: the binding emits `mut` exactly when the body (or a
    // nested fn) assigns it AT-or-AFTER this declaration — `js_mut_needed_at`
    // = the span-aware reassignment scan plus the lowering-mandated sets
    // (member writes, Date setters, eval restore, in-place sort roots). A
    // `let`/`var` nobody reassigns compiles as a plain `let`; a sibling loop
    // body's same-name re-declaration does not make THIS read-only instance
    // mutable; a `const` the lowering rewrites still gets `mut`.
    let mut_kw = if ctx.js_mut_needed_at(&name, decl_start) {
        "let mut"
    } else {
        "let"
    };
    // A borrow-wise string read (`Option<&str>`, see
    // `JsValue::borrowed_str`) is materialised at the declaration: the local
    // owns its String, and the borrow of the projection root must not
    // outlive this statement.
    let v = v.into_opt_str();
    // P1.15: a numeric literal initializer whose every later assignment is a
    // string conversion (`let x = 0.0; x = (a / b * 100).toFixed(2)`) — the
    // slot is a String at runtime, so bind it as one. See
    // `scan_str_var_hints`.
    let str_retyped = ctx.str_var_hints.borrow().contains(&name);
    // R1 type fact: `let total = 0` that later accumulates a FLOAT
    // (`total += parseFloat(fee)`) must bind f64 — an i64 slot rejects the
    // assignment and truncating would lose the cents. See
    // `scan_float_var_hints`.
    let v = if matches!(v.ty, JsType::Num) && ctx.float_var_hints.borrow().contains(&name) {
        let mut f = v;
        f.code = crate::rust_translator::expr::as_f64_paren(&f.code);
        f.ty = JsType::Float;
        f
    } else {
        v
    };
    let (rust_decl, var_kind) =
        decl_binding_for(&v, &name, ctx, mut_kw, init, str_retyped, decl_start)?;
    scope.declare(&name, var_kind);
    Ok(rust_decl)
}

/// `const order = await load(code, fields)` ->
/// typed deserialize into the route's projection struct.
pub(super) fn translate_load_decl(
    name: &str,
    init: &Expression<'_>,
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<String, TranslateError> {
    // Args: load(code, fields) — M1 requires both, fields as the literal name.
    if call.arguments.len() != 2 {
        return Err(TranslateError::unsupported(
            "load_arg_count",
            format!("{} args", call.arguments.len()),
        ));
    }
    // First arg: the entry-signature parameter (`[runtime_globals]`) OR any
    // string-shaped expression (N26: `load(order.gzctpay_refund_values?.[0]
    // ?.order_code, ...)` — 退费审核流程 L65 loads a DIFFERENT entity by a
    // computed pk; the `load` host fn takes any code).
    let first = call
        .arguments
        .first()
        .and_then(|a| a.as_expression())
        .ok_or_else(|| TranslateError::unsupported("load_arg_form", "arg 0"))?;
    let is_entry_param = matches!(first, Expression::Identifier(id) if crate::runtime_globals::is_param(id.name.as_str()));
    let code_expr = if is_entry_param
        && !ctx.in_helper.get()
        && !ctx.in_lib.get()
        && ctx.current_nested_fn.borrow().is_none()
    {
        // The route ENTRY's `code` is a `&str` signature param — pass it
        // BARE: a `&(code)` re-borrow is clippy `needless_borrow` on the
        // generated output. Helpers carry an OWNED String `code`
        // (`args.pop()` / a direct `String` param), so the guard excludes
        // every helper/lib context — those keep the borrow-only `&(code)`
        // form that fits both shapes (a same-tier helper was exactly the
        // routes/92_398de case).
        "code".to_string()
    } else {
        let v = crate::rust_translator::expr::translate_expr(first, ctx, scope)?;
        match v.ty {
            // A literal and the &str-shaped coercions pass bare.
            JsType::Str if v.code.starts_with('"') => v.code.clone(),
            JsType::Str => format!("&{}", crate::rust_translator::expr::method_recv(&v.code)),
            JsType::OptStr => v.unwrap_str_or_empty(),
            JsType::Json => format!("{}.as_str().unwrap_or(\"\")", v.code),
            other => {
                return Err(TranslateError::unsupported(
                    "load_first_arg_not_code",
                    format!(
                        "dynamic code type {}: {}",
                        other.name(),
                        stmt_snippet(
                            ctx.source,
                            first.span().start,
                            first.span().source_text(ctx.source),
                        )
                    ),
                ));
            }
        }
    };
    // Second arg must be the `fields` identifier — unless the selection is
    // DYNAMIC (T8).
    let second = call
        .arguments
        .get(1)
        .and_then(|a| a.as_expression())
        .ok_or_else(|| TranslateError::unsupported("load_arg_form", "arg 1"))?;
    let second_ok = matches!(second, Expression::Identifier(id) if id.name.as_str() == "fields");
    if !second_ok {
        // N26: an INLINE STRING-LITERAL selection (`load(<dynamic code>,
        // 'refund_info { refund_amount }')`, 退费审核流程 L65) — the entity pk
        // is computed, the projection is a known literal. Query with the
        // literal fields and bind a `serde_json::Value` (the selection is
        // narrower than the route's projection struct, so a typed
        // deserialize is impossible).
        if let Expression::StringLiteral(sl) = second {
            let fields = format!("r#\"{}\"#", sl.value);
            let order_json = crate::rust_translator::expr::fallible_call(
                ctx,
                crate::rust_translator::expr::layer_call("load", &[code_expr, fields]),
                crate::rust_translator::expr::CalleeErr::PlatformJson,
            );
            scope.declare(name, VarKind::JsonValue);
            return Ok(format!(
                "    let {}: serde_json::Value = {};\n",
                ctx.rust_name(name),
                order_json
            ));
        }
        // T8 dynamic projection: the selection is an inline string literal
        // (`load(code, "myself{closure_action form_type} status{set_at}")`,
        // routes/193) or any non-`fields` expression. The struct shape is
        // unknown at translate time, so the load binds a
        // `serde_json::Value` and every downstream `order.myself?.x` walks
        // the JSON chain (JS undefined reads) instead of a projection type.
        let v = crate::rust_translator::expr::translate_expr(init, ctx, scope)?;
        if v.ty != JsType::Json {
            return Err(TranslateError::unsupported(
                "load_fields_not_static",
                stmt_snippet(
                    ctx.source,
                    second.span().start,
                    second.span().source_text(ctx.source),
                ),
            ));
        }
        scope.declare(name, VarKind::JsonValue);
        return Ok(format!(
            "    let {}: serde_json::Value = {};\n",
            ctx.rust_name(name),
            v.code
        ));
    }

    let struct_name =
        ctx.projection_struct
            .clone()
            .ok_or_else(|| TranslateError::TypeConflict {
                detail: "load() called but route has no projection struct".to_string(),
            })?;

    let fields = fields_literal
        .as_ref()
        .ok_or_else(|| TranslateError::TypeConflict {
            detail: "load(code, fields) but no `const fields` declaration found".to_string(),
        })?;

    let mut out = String::new();
    out.push_str(&format!(
        "    let fields = r#\"{}\"#;\n",
        fields.trim_matches('\n')
    ));
    // The first arg marshals as `&(code)`: the route entry's `code` is a
    // `&str` param (`&&str` deref-coerces), while a same-tier helper's
    // `code` is an owned `String` local (`&String` coerces too) — bare
    // `code` only compiled for the former (routes/92_398de push_ai_audit_notice).
    out.push_str(&format!(
        "    let order_json = {};\n",
        crate::rust_translator::expr::fallible_call(
            ctx,
            crate::rust_translator::expr::layer_call(
                "load",
                &[code_expr.clone(), "fields".to_string()]
            ),
            crate::rust_translator::expr::CalleeErr::PlatformJson
        )
    ));
    // An `iter_callback` inline library reads the raw JSON AFTER this move —
    // keep it alive with a clone when the route uses one (mention check;
    // order_json is otherwise consumed by from_value).
    let keeps_json = crate::inline_libraries::source_mentions_iter_callback(ctx.source);
    let moved_json = if keeps_json {
        "order_json.clone()".to_string()
    } else {
        "order_json".to_string()
    };
    // N29: an expression-position DIRECT-field sort writes the sorted Vec
    // back into a projection field (`order.arr?.sort(cmp)` — the pre-scan
    // marks the root through json_sort_roots), so the projection ROOT must
    // bind `let mut` here even for a JS `const`.
    let mut_kw = if ctx.js_mut_needed(name) { " mut" } else { "" };
    out.push_str(&format!(
        "    let{mut_kw} {name}: types::{ty} = serde_json::from_value(if order_json.is_null() {{ o([]) }} else {{ {moved} }})\n",
        mut_kw = mut_kw,
        name = ctx.rust_name(name),
        ty = struct_name,
        moved = moved_json,
    ));
    out.push_str("        .map_err(|e| format!(\"load deserialize failed: {}\", e))?;\n");

    scope.declare(name, VarKind::Projection { struct_name });
    Ok(out)
}

/// save(code, input) — statement-position helper kept for the save-input rule
/// documentation; the actual translation goes through expr.rs's
/// `save_input_value` (M2 unified the two paths).
#[allow(dead_code)]
pub(super) fn save_input_arg(
    call: &CallExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<String, TranslateError> {
    let second = call
        .arguments
        .get(1)
        .and_then(|a| a.as_expression())
        .ok_or_else(|| TranslateError::unsupported("save_arg_form", "input arg"))?;

    let v = translate_expr(second, ctx, scope)?;
    match v.ty {
        JsType::Str => Ok(v.code),
        _ => Err(TranslateError::unsupported(
            "save_input_dynamic",
            format!("input type: {}", v.ty.name()),
        )),
    }
}

fn decl_no_init(
    name: &str,
    ctx: &RouteCtx,
    scope: &mut Scope,
    decl_start: u32,
) -> Result<String, TranslateError> {
    // P7 definite-assignment: a bare JS declaration whose every read is
    // dominated by a write emits WITHOUT the synthesized default — the
    // JS's first real write initializes it and the unused_assignments
    // warning on the synthesized value (a value JS never had) disappears.
    // The map value is the mut verdict: `true` keeps `mut` (a re-write or
    // `&mut` hand-off was proven), `false` emits a plain `let` — rustc
    // reports unused_mut on a bare decl whose every path initializes
    // exactly once, even with several assignment sites.
    let defer = ctx.definite_init_ok.borrow().get(name).copied();
    let rust = ctx.rust_name(name);
    let kw = match defer {
        Some(with_mut) => {
            if with_mut {
                "let mut"
            } else {
                "let"
            }
        }
        None => {
            if ctx.js_mut_needed_at(name, decl_start) {
                "let mut"
            } else {
                "let"
            }
        }
    };
    // P3-3b: a local whose later `=` awaits a boundary-struct row —
    // `let address_resp; address_resp = await getAddressByGPS(..)`.
    // Bind `let mut x: Option<S_..> = None;` (JS undefined = None, exactly
    // the row's null answer) so the assignment and every typed field read
    // stay out of the Value domain. OVERRIDES the json_var_hints demotion
    // below (an `x = await <anything>` would otherwise also claim the
    // name).
    // P3-3c-2: a transport row's per-site R (the (owner, name) artifact
    // evidence) is the same binding shape — the binding names THIS body's
    // resolved R struct.
    let transport_r = || ctx.transport_r_of(name);
    if let Some(struct_name) = ctx
        .boundary_var_hints
        .borrow()
        .get(name)
        .cloned()
        .or_else(transport_r)
    {
        scope.declare(
            name,
            VarKind::BoundaryStruct {
                name: struct_name.clone(),
            },
        );
        return Ok(if defer.is_some() {
            format!("    {kw} {rust}: Option<{struct_name}>;\n")
        } else {
            format!("    {kw} {rust}: Option<{struct_name}> = None;\n")
        });
    }
    // N24: `let match;` — the while-exec loop's match binding. The exec
    // result is a JSON array (match strings + two trailing state slots),
    // so the local is a serde_json::Value (routes/118 extractSpans).
    if ctx.regex_exec_targets.borrow().contains(name) {
        scope.declare(name, VarKind::JsonValue);
        return Ok(if defer.is_some() {
            format!("    {kw} {rust}: serde_json::Value;\n")
        } else {
            format!("    {kw} {rust}: serde_json::Value = serde_json::Value::Null;\n")
        });
    }
    if ctx.num_var_hints.borrow().contains(name) {
        scope.declare(name, VarKind::Num);
        return Ok(if defer.is_some() {
            format!("    {kw} {rust}: i64;\n")
        } else {
            format!("    {kw} {rust}: i64 = 0;\n")
        });
    }
    // L7-json: a later `x = await <json-host-call>` makes the
    // Option<String> default a poor fit for `.field` access — bind a
    // serde_json::Value local instead (116/117/84/159 `let resp;`).
    if ctx.json_var_hints.borrow().contains(name) {
        scope.declare(name, VarKind::JsonValue);
        return Ok(if defer.is_some() {
            format!("    {kw} {rust}: serde_json::Value;\n")
        } else {
            format!("    {kw} {rust}: serde_json::Value = serde_json::Value::Null;\n")
        });
    }
    // L7-null: an array assignment later makes the Option<String>
    // default unwritable — bind a Value list instead.
    if ctx.null_arr_hints.borrow().contains(name) {
        scope.declare(name, VarKind::JsonVec);
        return Ok(if defer.is_some() {
            format!("    {kw} {rust}: Vec<serde_json::Value>;\n")
        } else {
            format!("    {kw} {rust}: Vec<serde_json::Value> = Vec::new();\n")
        });
    }
    scope.declare(name, VarKind::OptStr);
    Ok(if defer.is_some() {
        format!("    {kw} {rust}: Option<String>;\n")
    } else {
        format!("    {kw} {rust}: Option<String> = None;\n")
    })
}

fn decl_null_init(
    name: &str,
    ctx: &RouteCtx,
    scope: &mut Scope,
    decl_start: u32,
) -> Result<String, TranslateError> {
    // Unused-mut kill: same rule as `decl_no_init` — `mut` exactly when the
    // body assigns the binding after this decl (`js_mut_needed_at`).
    let kw = if ctx.js_mut_needed_at(name, decl_start) {
        "let mut"
    } else {
        "let"
    };
    // P3-3b: same rule as `decl_no_init` — a local later assigned the
    // awaited result of a boundary-struct row binds Option<S_..>; a JS
    // `null` initializer is exactly None. P3-3c-2: a transport row's
    // per-site R evidence binds the same way.
    if let Some(struct_name) = ctx
        .boundary_var_hints
        .borrow()
        .get(name)
        .cloned()
        .or_else(|| ctx.transport_r_of(name))
    {
        scope.declare(
            name,
            VarKind::BoundaryStruct {
                name: struct_name.clone(),
            },
        );
        return Ok(format!(
            "    {kw} {}: Option<{struct_name}> = None;\n",
            ctx.rust_name(name)
        ));
    }
    if ctx.num_var_hints.borrow().contains(name) {
        scope.declare(name, VarKind::Num);
        return Ok(format!("    {kw} {}: i64 = 0;\n", ctx.rust_name(name)));
    }
    if ctx.json_var_hints.borrow().contains(name) {
        scope.declare(name, VarKind::JsonValue);
        return Ok(format!(
            "    {kw} {}: serde_json::Value = serde_json::Value::Null;\n",
            ctx.rust_name(name)
        ));
    }
    if ctx.null_arr_hints.borrow().contains(name) {
        scope.declare(name, VarKind::JsonVec);
        return Ok(format!(
            "    {kw} {}: Vec<serde_json::Value> = Vec::new();\n",
            ctx.rust_name(name)
        ));
    }
    scope.declare(name, VarKind::OptStr);
    Ok(format!(
        "    {kw} {}: Option<String> = None;\n",
        ctx.rust_name(name)
    ))
}

/// P3-3c-2 (ident payloads): the whole-literal claim of a transport row's
/// payload local (`const params = {..}` feeding `await golang(name, params)`).
/// The claim resolves the artifact's `(owner, var)` construction evidence
/// (non-Option `Obj(S_..)`, `literal:object`, complete) and binds the local
/// AS that struct — the emitter arm then passes `&params` with the same
/// name. Non-literal constructions are classified rejections (builders,
/// completing writes, conditional builds are the flip's iteration classes).
fn decl_transport_payload(
    init: &Expression<'_>,
    name: &str,
    row_js: &str,
    ctx: &RouteCtx,
    scope: &mut Scope,
    decl_start: u32,
) -> Result<String, TranslateError> {
    // P3-3c-2 (nested payloads): the artifact has NO (owner, var) local for a
    // nested fn body — the symbol table and the inference carry top-level fns
    // only, so a payload built inside `async function sub()` has no wire
    // evidence under its qualified owner. The whole-literal claim then rests
    // on THIS translation unit: the decl builds the per-site P struct from
    // its own literal (span-unique name; leaves typed by translate_expr
    // exactly like the inline literal sites, same fail-closed leaf rules).
    let owner = ctx.owner_fn.borrow().clone();
    if crate::boundary_sig::boundary_local_origin(&owner, name).is_none() {
        let Expression::ObjectExpression(obj) = init else {
            return Err(TranslateError::unsupported(
                "payload_decl_not_literal",
                format!(
                    "`{name}` feeds `{row_js}`'s payload, `{owner}` has no artifact local, \
                     and its initializer is a {} — only a whole object literal is claimable",
                    init_shape(init)
                ),
            ));
        };
        let synth = format!(
            "S_{}_{}_d{}",
            crate::symbol_table::module_slug(&ctx.rel_path),
            crate::rust_translator::expr::rust_ident(name),
            decl_start
        );
        let line = crate::rust_translator::line_of(ctx.source, decl_start) as u32;
        let literal = crate::rust_translator::expr::payload_literal_from_local(
            obj, &synth, ctx, scope, row_js, line,
        )?;
        scope.declare(name, VarKind::PayloadStruct { name: synth });
        let kw = if ctx.js_mut_needed_at(name, decl_start) {
            "let mut"
        } else {
            "let"
        };
        return Ok(format!("    {kw} {} = {};\n", ctx.rust_name(name), literal));
    }
    let struct_name = crate::rust_translator::expr::payload_claim_struct(name, ctx)?;
    let Expression::ObjectExpression(obj) = init else {
        return Err(TranslateError::unsupported(
            "payload_decl_not_literal",
            format!(
                "`{name}` feeds `{row_js}`'s payload but its initializer is a {} — only a \
                 whole object literal is claimable",
                init_shape(init)
            ),
        ));
    };
    let (binding, literal) =
        match crate::rust_translator::expr::payload_struct_literal(obj, &struct_name, ctx, scope) {
            Ok(literal) => (struct_name.clone(), literal),
            // P3-3c-2 (multi-literal payloads): the artifact struct is the union
            // of several block-scoped bindings sharing the var name — two
            // branches feeding two DIFFERENT endpoints. THIS binding's literal
            // is its own wire's whole truth: fall back to a per-binding view of
            // the merged table (fields spelled by the literal, at the merged
            // table's tys). A binding whose own literal is COMPLETE against the
            // merged struct never lands here; an empty base literal
            // (`let params = {}` + reassignments/assigns) is NOT a view — the
            // original error owns it.
            Err(e) if e.feature_name() == "payload_decl_coverage" && !obj.properties.is_empty() => {
                let synth = format!(
                    "S_{}_{}_d{}",
                    crate::symbol_table::module_slug(&ctx.rel_path),
                    crate::rust_translator::expr::rust_ident(name),
                    decl_start
                );
                let line = crate::rust_translator::line_of(ctx.source, decl_start) as u32;
                // The static keys this body writes onto the payload after
                // the declaration — the view types them Option-wrapped and
                // the write statements lower into struct field writes.
                let completions = ctx.payload_completions_of(name);
                let literal = crate::rust_translator::expr::payload_literal_site_view(
                    obj,
                    &struct_name,
                    &synth,
                    &completions,
                    ctx,
                    scope,
                    row_js,
                    line,
                )?;
                ctx.register_payload_site_view(synth.clone(), struct_name.clone());
                (synth, literal)
            }
            Err(e) => return Err(e),
        };
    scope.declare(
        name,
        VarKind::PayloadStruct {
            name: binding.clone(),
        },
    );
    // `mut` exactly when the body writes at-or-after this decl (the same
    // span-aware gate every decl path uses — completing member writes keep
    // `mut`; the flip's claim surface is read-only so pure sites stay `let`).
    let kw = if ctx.js_mut_needed_at(name, decl_start) {
        "let mut"
    } else {
        "let"
    };
    Ok(format!("    {kw} {} = {};\n", ctx.rust_name(name), literal))
}

/// A short human name of an initializer's shape (the payload-decl error
/// context; keep it aligned with `literal::expr_variant_name`'s families).
fn init_shape(init: &Expression<'_>) -> &'static str {
    match init {
        Expression::ObjectExpression(_) => "object literal",
        Expression::ArrayExpression(_) => "array literal",
        Expression::CallExpression(_) => "call",
        Expression::AwaitExpression(_) => "await",
        Expression::ConditionalExpression(_) => "ternary",
        Expression::NewExpression(_) => "new",
        Expression::ArrowFunctionExpression(_) => "arrow function",
        _ => "non-literal expression",
    }
}

fn decl_json_var_fallback(
    init: &Expression<'_>,
    name: &str,
    ctx: &RouteCtx,
    scope: &mut Scope,
    decl_start: u32,
) -> Result<String, TranslateError> {
    let v = translate_expr(init, ctx, scope)?;
    let init_code = if matches!(init, Expression::ArrayExpression(arr) if arr.elements.is_empty()) {
        // N24: `let x = []` rebound to JSON — serialize the EMPTY literal
        // directly; `to_value(&(&[]))` cannot infer the element type.
        "serde_json::Value::Array(Vec::new())".to_string()
    } else if v.ty == JsType::Json {
        // JS assignment copies; a bare identifier RHS must not move the
        // source local (routes/80 `let ZDOrderData = data`).
        if matches!(init, Expression::Identifier(_)) {
            format!("{}.clone()", v.code)
        } else {
            v.code
        }
    } else {
        format!(
            "serde_json::to_value({}).unwrap_or(serde_json::Value::Null)",
            v.value_arg()
        )
    };
    scope.declare(name, VarKind::JsonValue);
    // Unused-mut kill: `js_mut_needed_at` subsumes the JS `let`/`var` kind
    // (a reassigned `let` is in the span table) and keeps the N23/N25
    // lowering-mandated muts for JS `const` (sort root / Date setter).
    let mut_kw = if ctx.js_mut_needed_at(name, decl_start) {
        "let mut"
    } else {
        "let"
    };
    Ok(format!(
        "    {mut_kw} {}: serde_json::Value = {};\n",
        ctx.rust_name(name),
        crate::rust_translator::expr::unwrap_outer_parens(&init_code)
    ))
}

fn decl_awaited_host_call(
    init: &Expression<'_>,
    call: &CallExpression<'_>,
    name: &str,
    ctx: &RouteCtx,
    scope: &mut Scope,
    decl_start: u32,
) -> Result<Option<String>, TranslateError> {
    if let Expression::Identifier(id) = &call.callee {
        // P1.13: a locally declared function shadows the host table,
        // so the typed-local binding below does not apply to it — it
        // dispatches as a helper (Json) like any other call.
        let shadowed = ctx.local_fn_names.contains(id.name.as_str());
        if let Some(spec) = (!shadowed)
            .then(|| crate::rust_translator::expr::awaited_host_call(id.name.as_str()))
            .flatten()
        {
            let v = crate::rust_translator::expr::translate_expr(init, ctx, scope)?.into_opt_str();
            // Unused-mut kill: same span-aware rule as every other decl path
            // (`js_mut_needed_at` — reassignment scan + lowering-mandated sets).
            let mut_kw = if ctx.js_mut_needed_at(name, decl_start) {
                "let mut"
            } else {
                "let"
            };
            let (decl, kind) = match v.ty {
                // P3-3b: an awaited boundary-struct row — the slot is the
                // row's `Option<S_..>`. The JsType carries no identity; the
                // struct name rides the boundary_var_hints scan (which put
                // this name in its map exactly because the initializer is
                // this row's call).
                JsType::OptStruct => {
                    let Some(struct_name) = ctx
                        .boundary_var_hints
                        .borrow()
                        .get(name)
                        .cloned()
                        // P3-3c-2: a transport row's per-site R (the
                        // (owner, name) artifact evidence — golang-family
                        // call sites under a flipped row).
                        .or_else(|| ctx.transport_r_of(name))
                    else {
                        return Err(TranslateError::unsupported(
                            "await_decl_type",
                            format!(
                                "{name}: Option<struct> await result with no boundary row \
                                 identity (not a boundary-row local?)"
                            ),
                        ));
                    };
                    (
                        format!(
                            "    {} {}: Option<{}> = {};\n",
                            mut_kw,
                            ctx.rust_name(name),
                            struct_name,
                            crate::rust_translator::expr::unwrap_outer_parens(&v.code)
                        ),
                        VarKind::BoundaryStruct { name: struct_name },
                    )
                }
                JsType::Bool => (
                    format!(
                        "    {} {}: bool = {};\n",
                        mut_kw,
                        ctx.rust_name(name),
                        crate::rust_translator::expr::unwrap_outer_parens(&v.code)
                    ),
                    VarKind::Bool,
                ),
                JsType::Num => (
                    format!(
                        "    {} {}: i64 = {};\n",
                        mut_kw,
                        ctx.rust_name(name),
                        crate::rust_translator::expr::unwrap_outer_parens(&v.code)
                    ),
                    VarKind::Num,
                ),
                JsType::OptStr => (
                    format!(
                        "    {} {}: Option<String> = {};\n",
                        mut_kw,
                        ctx.rust_name(name),
                        crate::rust_translator::expr::unwrap_outer_parens(&v.code)
                    ),
                    VarKind::OptStr,
                ),
                JsType::Str => (
                    format!(
                        "    {} {}: String = {};\n",
                        mut_kw,
                        ctx.rust_name(name),
                        crate::rust_translator::expr::unwrap_outer_parens(&v.code)
                    ),
                    VarKind::Str,
                ),
                JsType::Float => (
                    format!(
                        "    {} {}: f64 = {};\n",
                        mut_kw,
                        ctx.rust_name(name),
                        crate::rust_translator::expr::unwrap_outer_parens(&v.code)
                    ),
                    VarKind::Float,
                ),
                JsType::Json => (
                    format!(
                        "    {} {}: serde_json::Value = {};\n",
                        mut_kw,
                        ctx.rust_name(name),
                        crate::rust_translator::expr::unwrap_outer_parens(&v.code)
                    ),
                    VarKind::JsonValue,
                ),
                JsType::JsonVec => (
                    format!(
                        "    {} {}: Vec<serde_json::Value> = {};\n",
                        mut_kw,
                        ctx.rust_name(name),
                        crate::rust_translator::expr::unwrap_outer_parens(&v.code)
                    ),
                    VarKind::JsonVec,
                ),
                // `const ids = await listIds()` — a host call declared
                // `Vec<String>`; the slice form is materialized so
                // later `.get(i)`/`.push(..)` see an owned Vec.
                JsType::VecStr => (
                    format!(
                        "    {} {}: Vec<String> = {};\n",
                        mut_kw,
                        ctx.rust_name(name),
                        crate::rust_translator::expr::unwrap_outer_parens(&v.code)
                    ),
                    VarKind::VecStr,
                ),
                JsType::StrArr => (
                    format!(
                        "    {} {}: Vec<String> = {}.iter().map(|s| (*s).to_string()).collect();\n",
                        mut_kw,
                        ctx.rust_name(name),
                        crate::rust_translator::expr::method_recv(
                            &crate::rust_translator::expr::strip_slice_amp(&v.code)
                        )
                    ),
                    VarKind::VecStr,
                ),
                ty => {
                    return Err(TranslateError::unsupported(
                        "await_decl_type",
                        format!("{}: {}", name, ty.name()),
                    ));
                }
            };
            let _ = spec;
            scope.declare(name, kind);
            return Ok(Some(decl));
        }
    }
    Ok(None)
}

fn decl_binding_for(
    v: &JsValue,
    name: &str,
    ctx: &RouteCtx,
    mut_kw: &str,
    init: &Expression<'_>,
    str_retyped: bool,
    decl_start: u32,
) -> Result<(String, VarKind), TranslateError> {
    Ok(match v.ty {
        // Str init: a `&'static str` literal needs `.to_string()` to bind
        // as an owned String local (later reassignment `x = "y"` also
        // assigns a &str — both handled by keeping the local String and
        // calling .to_string() on the assign path, which is always a
        // literal in the corpus). format!/concat expressions are already
        // String — leave untouched. Detect literals by their quoted form.
        JsType::Str => {
            // Owned-expression inits (format!/concat chains, `x.to_string()`)
            // are already String — leave untouched. Everything else
            // (literals, &str locals/params like `source_code = code`)
            // converts via .to_string() — the declared local is String and
            // a bare &str init would not compile (route/56.js).
            let already_owned = v.code.starts_with("format!") || v.code.ends_with(".to_string()");
            let init_code = if already_owned {
                v.code.clone()
            } else {
                format!("{}.to_string()", v.code)
            };
            (
                format!(
                    "    {} {}: String = {};\n",
                    mut_kw,
                    ctx.rust_name(name),
                    init_code
                ),
                VarKind::Str,
            )
        }
        JsType::Num if str_retyped => (
            format!(
                "    {} {}: String = {}.to_string();\n",
                mut_kw,
                ctx.rust_name(name),
                crate::rust_translator::expr::method_recv(&v.code)
            ),
            VarKind::Str,
        ),
        JsType::Num => (
            format!(
                "    {} {}: i64 = {};\n",
                mut_kw,
                ctx.rust_name(name),
                crate::rust_translator::expr::unwrap_outer_parens(&v.code)
            ),
            VarKind::Num,
        ),
        JsType::Float if str_retyped => (
            format!(
                "    {} {}: String = {}.to_string();\n",
                mut_kw,
                ctx.rust_name(name),
                crate::rust_translator::expr::method_recv(&v.code)
            ),
            VarKind::Str,
        ),
        JsType::Float => (
            format!(
                "    {} {}: f64 = {};\n",
                mut_kw,
                ctx.rust_name(name),
                crate::rust_translator::expr::unwrap_outer_parens(&v.code)
            ),
            VarKind::Float,
        ),
        JsType::Bool => (
            format!(
                "    {} {}: bool = {};\n",
                mut_kw,
                ctx.rust_name(name),
                crate::rust_translator::expr::unwrap_outer_parens(&v.code)
            ),
            VarKind::Bool,
        ),
        // JSON-chain leaf bound to a local (83.js
        // `const order83FirstOrder = queryResult.q?.[0]`): the Rust local
        // binds the OptStr string extraction (string uses are the common
        // case — zero regression), but the KEPT Value expression is
        // recorded on the VarKind so later member accesses
        // (`x?.myself?.code`) descend through the Value, not the string.
        // MUST precede the plain OptStr arm (match order).
        JsType::OptStr if v.json_leaf_truthy.is_some() => {
            // json_leaf_truthy = `(RAW).unwrap_or(serde_json::Value::Null)`
            // — RAW is the Option<&Value>/Option<Value> keep chain.
            let keep_raw = v
                .json_leaf_truthy
                .as_ref()
                .unwrap()
                .strip_suffix(".unwrap_or(serde_json::Value::Null)")
                .map(|s| s.to_string())
                .unwrap_or_else(|| v.json_leaf_truthy.as_ref().unwrap().clone());
            // N23f: an alias whose root is dead after this decl binds an
            // OWNED Value copy instead of the leaf extraction — a
            // write-through forEach receiver through the alias
            // (`once?.attr_list`) then mutates the copy (routes/32订单修改).
            if ctx.alias_copy_hints.borrow().contains(name) {
                (
                    format!(
                        "    {} {}: serde_json::Value = {}.unwrap_or(serde_json::Value::Null);\n",
                        mut_kw,
                        ctx.rust_name(name),
                        crate::rust_translator::expr::method_recv(&keep_raw)
                    ),
                    VarKind::JsonValue,
                )
            } else {
                (
                    format!(
                        "    {} {}: Option<String> = {};\n",
                        mut_kw,
                        ctx.rust_name(name),
                        crate::rust_translator::expr::unwrap_outer_parens(&v.code)
                    ),
                    VarKind::JsonLeaf { keep: keep_raw },
                )
            }
        }
        // Option locals keep their exact kind so later truthiness /
        // comparisons generate the right Rust (map_or / as_deref).
        JsType::OptStr => (
            format!(
                "    {} {}: Option<String> = {};\n",
                mut_kw,
                ctx.rust_name(name),
                crate::rust_translator::expr::unwrap_outer_parens(&v.code)
            ),
            VarKind::OptStr,
        ),
        JsType::OptNum => (
            format!(
                "    {} {}: Option<i64> = {};\n",
                mut_kw,
                ctx.rust_name(name),
                crate::rust_translator::expr::unwrap_outer_parens(&v.code)
            ),
            VarKind::OptNum,
        ),
        // Array locals (M2 batch3):
        // - StrArr (`&["a","b"]` static): bind as a fixed-size borrowed
        //   slice; const arrays are the corpus norm, `let` is rare — keep
        //   the borrowed form (no allocation).
        // - VecStr (`vec![...]` owned): bind as Vec<String>, `let` gets mut
        //   so `.push()` (113.js) compiles.
        //
        // Empty-array collector pre-flagged by scan_json_vec_hints (e.g.
        // 160/附件上传 `let uploadFile = []` then `.push({file_name...})`):
        // bind as `Vec<serde_json::Value>` (JsonVec) — MUST precede the
        // StrArr arm (an empty literal is StrArr).
        JsType::StrArr if ctx.json_vec_hints.borrow().contains(&name.to_string()) => {
            // Pushed later (that is what the hint promises) — `mut` only
            // when the pushes really exist after this decl (span-aware scan).
            let kw = if ctx.js_mut_needed_at(name, decl_start) {
                "let mut"
            } else {
                "let"
            };
            (
                format!(
                    "    {kw} {}: Vec<serde_json::Value> = Vec::new();\n",
                    ctx.rust_name(name)
                ),
                VarKind::JsonVec,
            )
        }
        // `let arr = []` reaches here as StrArr with the literal `&[]`, but
        // the kind recorded is VecStr — and a `&[_; 0]` cannot be reassigned
        // (`x = <deferred>` would be a type error), nor does `x.push(..)`
        // exist on it. An EMPTY literal carries no static elements, so bind
        // the owned `Vec<String>` the kind promises. Non-empty literals stay
        // borrowed: their elements are real `&str`s, and every corpus use is
        // read-only. MUST precede the general StrArr arm.
        JsType::StrArr if v.code == "&[]" => (
            format!(
                "    {} {}: Vec<String> = Vec::new();\n",
                mut_kw,
                ctx.rust_name(name)
            ),
            VarKind::VecStr,
        ),
        // Non-empty string-literal array: the LITERAL is a borrowed
        // `&[&str]` (that is what every expression position expects, and it
        // pairs with `&[]` fallbacks), but the recorded kind is VecStr —
        // whose readers assume an OWNED `Vec<String>`: `v[i]` lowers to
        // `.get(i).cloned()` typed `Option<String>`, `v.push(..)` needs
        // `Vec::push`. Binding the slice here made the two disagree and only
        // surfaced as an E0308 in the consumer (routes/104选号完成:
        // `let phoneType = phoneTypeList[i]`). Clone the elements once at the
        // declaration so declaration and kind agree.
        JsType::StrArr => (
            format!(
                "    {} {}: Vec<String> = {}.iter().map(|s| (*s).to_string()).collect();\n",
                mut_kw,
                ctx.rust_name(name),
                crate::rust_translator::expr::method_recv(
                    &crate::rust_translator::expr::strip_slice_amp(&v.code)
                )
            ),
            VarKind::VecStr,
        ),
        // Static numeric array — bind the slice directly.
        JsType::NumArr => (
            format!(
                "    {} {} = {};\n",
                mut_kw,
                ctx.rust_name(name),
                crate::rust_translator::expr::unwrap_outer_parens(&v.code)
            ),
            VarKind::Opaque,
        ),
        JsType::VecStr => (
            format!(
                "    {} {}: Vec<String> = {};\n",
                mut_kw,
                ctx.rust_name(name),
                crate::rust_translator::expr::unwrap_outer_parens(&v.code)
            ),
            VarKind::VecStr,
        ),
        // A JS `const s = new Set()` is mutable in JS (const binds the
        // reference, not the contents) — `mut` when the container methods
        // really run (the reassignment scan collects `add`/`set`/`delete`
        // /`clear` receivers); a read-only container stays a plain `let`.
        JsType::StrSet | JsType::StrMap => {
            let (ty, kind) = if v.ty == JsType::StrSet {
                ("Vec<String>", VarKind::StrSet)
            } else {
                ("Vec<(String, String)>", VarKind::StrMap)
            };
            let kw = if ctx.js_mut_needed_at(name, decl_start) {
                "let mut"
            } else {
                "let"
            };
            (
                format!(
                    "    {kw} {}: {} = {};\n",
                    ctx.rust_name(name),
                    ty,
                    crate::rust_translator::expr::unwrap_outer_parens(&v.code)
                ),
                kind,
            )
        }
        JsType::OptStrArr => (
            format!(
                "    {} {}: Option<Vec<String>> = {};\n",
                mut_kw,
                ctx.rust_name(name),
                crate::rust_translator::expr::unwrap_outer_parens(&v.code)
            ),
            VarKind::OptStrArr,
        ),
        JsType::Json => {
            // `let ZDOrderData = data` — aliasing a serde_json::Value local.
            // Value is not Copy: a bare-identifier init would MOVE the source
            // and break later reads of it (80数据更新.js reads `data` in the
            // very next if-condition). Clone on the bare-identifier alias path;
            // constructed expressions (json!/host calls) move as before.
            let init_code = if let Expression::Identifier(id) = init {
                // The emitted code is the RUST spelling (`ctx.rust_name`), so
                // compare against that spelling — the JS identifier name
                // (`protocolContent`) differs from the emitted local
                // (`protocol_content`) and the clone would be skipped,
                // moving the source local (routes/118 `content =
                // protocolContent` read `protocol_content` afterwards).
                if v.code == ctx.rust_name(id.name.as_str()) {
                    format!("{}.clone()", v.code)
                } else {
                    v.code.clone()
                }
            } else {
                v.code.clone()
            };
            let kw = if ctx.js_mut_needed_at(name, decl_start) {
                "let mut"
            } else {
                "let"
            };
            (
                format!(
                    // JS `const obj = {...}` still allows `obj[k] = v`
                    // (binding vs object immutability) — `mut` for the
                    // member-write path (member_write_hints) and any plain
                    // reassignment after this decl (span table).
                    "    {kw} {}: serde_json::Value = {};\n",
                    ctx.rust_name(name),
                    crate::rust_translator::expr::unwrap_outer_parens(&init_code)
                ),
                VarKind::JsonValue,
            )
        }
        // `Vec<Option<String>>` — `map` over a projection struct list whose
        // leaf is a nullable string (`order.accept_complete_values?.map(item
        // => item.operate_type) || []`, routes/17.js). The emitted
        // `collect::<Vec<Option<String>>>()` already carries the type, so the
        // binding needs no annotation.
        JsType::VecOptStr => (
            format!(
                "    {} {} = {};\n",
                mut_kw,
                ctx.rust_name(name),
                crate::rust_translator::expr::unwrap_outer_parens(&v.code)
            ),
            VarKind::VecOptStr,
        ),
        JsType::Struct => (
            format!(
                "    {} {} = {};\n",
                mut_kw,
                ctx.rust_name(name),
                crate::rust_translator::expr::unwrap_outer_parens(&v.code)
            ),
            VarKind::Opaque,
        ),
        // find-result on a dynamic-JSON array: Option<Value> (cloned
        // element). Keep the exact kind so member access (`x.field`) walks
        // the JSON chain and truthiness/`=== null` see the kept Value.
        JsType::OptJson => (
            format!(
                "    {} {}: Option<serde_json::Value> = {};\n",
                mut_kw,
                ctx.rust_name(name),
                crate::rust_translator::expr::unwrap_outer_parens(&v.code)
            ),
            VarKind::JsonFindOpt,
        ),
        // filter-result on a dynamic-JSON array: Vec<Value>. Supports
        // `.length`, indexed access and re-running find/some on it.
        JsType::JsonVec => {
            // A block initializer from the array lowering arrives as
            // `({ ... })`; the decl RHS takes the block BARE
            // (`let x: Vec<Value> = { .. };` — clippy flags the parens).
            let rhs = {
                let t = v.code.trim();
                if t.starts_with("({") && t.ends_with("})") {
                    crate::rust_translator::expr::strip_outer_parens(t).to_string()
                } else {
                    crate::rust_translator::expr::unwrap_outer_parens(t).to_string()
                }
            };
            (
                format!(
                    "    {} {}: Vec<serde_json::Value> = {};\n",
                    mut_kw,
                    ctx.rust_name(name),
                    rhs
                ),
                VarKind::JsonVec,
            )
        }
        JsType::Unit => {
            return Err(TranslateError::unsupported(
                "decl_unit_value",
                format!("{} = void expr", name),
            ));
        }
        JsType::OptList => {
            // Option<Vec<struct>> from projection chain — let Rust infer.
            // With an elem_chain provenance this is a STRUCT list (e.g.
            // `attr_list`): register OptStructList so find/some/filter
            // predicates and indexed element access resolve the element
            // struct through the original projection walk. Without the
            // provenance (schema-less fallback) keep OptStrArr behavior.
            // N43: an in-place sort result that already wrote back into its
            // source field has NO live binding — every JS read re-queries the
            // field (`sorted[0]`), so emit `_sorted` (routes/11).
            let bind = if v.sorted_writeback {
                format!("_{}", ctx.rust_name(name))
            } else {
                ctx.rust_name(name)
            };
            if let Some((src_root, path)) = v.elem_chain.clone() {
                (
                    format!(
                        "    {} {} = {};\n",
                        mut_kw,
                        bind,
                        crate::rust_translator::expr::unwrap_outer_parens(&v.code)
                    ),
                    VarKind::OptStructList {
                        root: src_root,
                        path,
                        // `non_null_list` means the Rust value is a bare
                        // `Vec<T>` (a sort() result), not `Option<Vec<T>>`.
                        owned: v.non_null_list,
                    },
                )
            } else {
                (
                    format!(
                        "    {} {} = {};\n",
                        mut_kw,
                        bind,
                        crate::rust_translator::expr::unwrap_outer_parens(&v.code)
                    ),
                    VarKind::OptStrArr,
                )
            }
        }
        JsType::OptStruct if v.elem_chain.is_some() => {
            // find-result ELEMENT local (e.g. `fkbObj = attr_list.find(...)`)
            // — Option<elem>; single-field member access resolves through
            // the original projection walk in finish_chain.
            let (src_root, path) = v.elem_chain.clone().expect("checked above");
            (
                format!(
                    "    {} {} = {};\n",
                    mut_kw,
                    ctx.rust_name(name),
                    crate::rust_translator::expr::unwrap_outer_parens(&v.code)
                ),
                VarKind::StructElemOwned {
                    root: src_root,
                    path,
                },
            )
        }
        JsType::OptStruct if v.proj_chain.is_some() => {
            // N23f: when the alias's ROOT is dead after this declaration, the
            // alias binds an OWNED JSON deep copy — a write-through forEach
            // receiver through the alias then mutates the copy (the only
            // reader), instead of needing `&mut` struct-element iteration on
            // a borrowed projection chain (routes/32订单修改 `once`/`monthly`).
            if ctx.alias_copy_hints.borrow().contains(name) {
                (
                    format!(
                        "    {} {}: serde_json::Value = serde_json::to_value({}).unwrap_or(serde_json::Value::Null);\n",
                        mut_kw,
                        ctx.rust_name(name),
                        v.value_arg()
                    ),
                    VarKind::JsonValue,
                )
            } else {
                // Struct-leaf projection chain bound to a local — register as
                // a ProjectionAlias so later member accesses extend the chain.
                let (src_root, path) = v.proj_chain.clone().expect("checked above");
                (
                    format!(
                        "    {} {} = {};\n",
                        mut_kw,
                        ctx.rust_name(name),
                        crate::rust_translator::expr::unwrap_outer_parens(&v.code)
                    ),
                    VarKind::ProjectionAlias {
                        root: src_root,
                        path,
                    },
                )
            }
        }
        _ => (
            format!(
                "    {} {} = {};\n",
                mut_kw,
                ctx.rust_name(name),
                crate::rust_translator::expr::unwrap_outer_parens(&v.code)
            ),
            VarKind::Opaque,
        ),
    })
}

/// N48a: `let x;` IMMEDIATELY followed by an if/ELSE whose BOTH arms are a
/// single plain `x = <expr>;` assignment — emit
/// `let x: T = if cond { .. } else { .. };` (clippy needless_late_init on
/// the emitted tree; util.rs ×4, order_data.rs, create_sms, workbench531,
/// routes_118/119/171/49/91, control_address_list).
///
/// Returns `(code, statements consumed)`. EVERYTHING falls back safely: any
/// shape mismatch emits just the bare declaration (the if/else then
/// translates normally through the main loop) — the merge is purely a
/// formatting optimization, never a correctness dependency. The arm text
/// check (`{rust} = ` prefix on the FIRST line, `;` on the last) rejects
/// await-hoist prelude forms (`let __v = ..; x = __v;`) whose first line
/// never matches, so no statement can silently end up inside an arm value.
pub(crate) fn try_merge_late_init<'a, 'b>(
    stmts: &[&'a Statement<'a>],
    ctx: &RouteCtx<'b>,
    scope: &mut Scope,
    fields_literal: &Option<String>,
) -> Result<Option<(String, usize)>, TranslateError> {
    if stmts.len() < 2 {
        return Ok(None);
    }
    // 1) a bare single-declarator let/var — OR (N48a-2) one carrying a
    //    divorceable literal initializer whose first real use is the fold
    //    anchor (definite_init::foldable_init_decls): the initializer is
    //    dead on every read path, so the declaration folds the same way a
    //    bare one does.
    let Statement::VariableDeclaration(vd) = stmts[0] else {
        return Ok(None);
    };
    if !matches!(
        vd.kind,
        oxc::ast::ast::VariableDeclarationKind::Let | oxc::ast::ast::VariableDeclarationKind::Var
    ) {
        return Ok(None);
    }
    if vd.declarations.len() != 1 {
        return Ok(None);
    }
    let d = &vd.declarations[0];
    let mut deferred_init = false;
    if let Some(init) = d.init.as_ref() {
        if let Some(name) = d.id.get_identifier_name() {
            if ctx.fold_init_decls.borrow().contains_key(name.as_str())
                && crate::rust_translator::stmt::definite_init::init_is_divorceable(init)
            {
                deferred_init = true;
            }
        }
        if !deferred_init {
            return Ok(None);
        }
    }
    let Some(js_name) = d.id.get_identifier_name() else {
        return Ok(None);
    };
    let js_name = js_name.to_string();

    // 2) window scan for the merge anchor. Middle statements must not
    //    mention the target (a read = JS-undefined semantics; a write makes
    //    the first assignment below not the first write — both break the
    //    merge). Control-flow statements in the middle are FINE: their
    //    position is unchanged and the merged statement after them keeps
    //    the same reachability.
    let anchor = find_late_init_anchor(stmts, ctx, &js_name);
    let Some((ai, kind)) = anchor else {
        return Ok(None);
    };

    // 3) the declaration's own emission (declares the scope entry) —
    //    parse the mut keyword + type annotation out of it. A bare decl
    //    goes through `decl_no_init` (the P7 defer verdict); an N48a-2
    //    initialized one translates normally and the DEAD LITERAL is then
    //    stripped by the same text surgery N49 uses (`strip_dead_init`
    //    runs inside `translate_var_decl`), yielding the identical
    //    `let [mut] x: T;` shape the fold machinery consumes.
    let rust = ctx.rust_name(&js_name);
    let decl_text = if deferred_init {
        // strip via the FOLD map's own mut verdict (the N49 collector skips
        // foldable names, so `dead_init_decls` has no entry and
        // `strip_dead_init` would keep the literal — double init).
        let with_mut = ctx.fold_init_decls.borrow().get(js_name.as_str()).copied();
        let text = translate_declarator(d, vd.kind, ctx, scope, fields_literal)?;
        strip_dead_init_with_mut(&text, &js_name, ctx, with_mut)
    } else {
        decl_no_init(&js_name, ctx, scope, d.span.start)?
    };
    let inner = decl_text.trim().trim_end_matches(';').trim();
    let after_let = inner.strip_prefix("let ").unwrap_or(inner);
    let (mut_kw, rest) = after_let
        .strip_prefix("mut ")
        .map(|r| ("mut ", r))
        .unwrap_or(("", after_let));
    let Some(ty) = rest.strip_prefix(&format!("{rust}: ")) else {
        // Unexpected decl shape: emit the bare decl only.
        return Ok(Some((decl_text, 1)));
    };
    let ty = ty.to_string();

    // 4) middle statements (between the decl and the anchor) translate
    //    normally — they neither read nor write the target.
    let mut mid_code = String::new();
    for s in &stmts[1..ai] {
        mid_code.push_str(&super::translate_stmt(s, ctx, scope, fields_literal)?);
    }

    match kind {
        LateInitAnchor::IfElse => {
            let Statement::IfStatement(it) = stmts[ai] else {
                unreachable!("find_late_init_anchor guarantees an if/else here");
            };
            let Some(alt) = it.alternate.as_ref() else {
                unreachable!();
            };
            // Block-form conditions interact with the merged `let` (hoist
            // shapes); not worth the matrix — bail to the bare decl.
            let cond = crate::rust_translator::defer::resolve_expr_owned(&it.test, ctx, scope)?;
            let cond_raw = cond.truthy();
            let cond_code = crate::rust_translator::expr::unwrap_cond_parens(&cond_raw);
            if cond_code.starts_with('{') || cond_code.starts_with("({") {
                return Ok(Some((decl_text, 1)));
            }
            // Arm bodies: PREFIX STATEMENTS are allowed inside each arm
            // (anything not mentioning the target and not control flow) —
            // they stay inside the block expression, ahead of the value.
            let mut arm_text = |body: &'a Statement<'a>| -> Result<Option<String>, TranslateError> {
                let list: Vec<&'a Statement<'a>> = match body {
                    Statement::BlockStatement(b) => b.body.iter().collect(),
                    single => vec![single],
                };
                let Some(last_i) = list
                    .iter()
                    .rposition(|s| !matches!(s, Statement::EmptyStatement(_)))
                else {
                    return Ok(None);
                };
                // AST: the last real statement is a plain `x = ..`.
                let Statement::ExpressionStatement(es) = list[last_i] else {
                    return Ok(None);
                };
                let Expression::AssignmentExpression(a) = &es.expression else {
                    return Ok(None);
                };
                if a.operator != oxc::ast::ast::AssignmentOperator::Assign {
                    return Ok(None);
                }
                match &a.left {
                    oxc::ast::ast::AssignmentTarget::AssignmentTargetIdentifier(id)
                        if id.name.as_str() == js_name.as_str() => {}
                    _ => return Ok(None),
                }
                // AST: prefix statements mention neither the target nor
                // diverge (return/break/continue/throw would make the
                // arm value unreachable).
                for p in &list[..last_i] {
                    use oxc::ast::ast::Statement as St;
                    if matches!(
                        p,
                        St::ReturnStatement(_)
                            | St::BreakStatement(_)
                            | St::ContinueStatement(_)
                            | St::ThrowStatement(_)
                    ) {
                        return Ok(None);
                    }
                    if source_mentions_word(ctx, p, js_name.as_str()) {
                        return Ok(None);
                    }
                }
                // Translate the arm's statements in order; the output's
                // FIRST line starting with `{rust} = ` is the assignment
                // (prefix translations never mention the rust name —
                // their JS sources do not mention the JS name).
                let mut text = String::new();
                for s in &list[..=last_i] {
                    text.push_str(&super::translate_stmt(s, ctx, scope, fields_literal)?);
                }
                let lines: Vec<&str> = text.lines().collect();
                let pos = lines
                    .iter()
                    .position(|l| l.trim_start().starts_with(&format!("{rust} = ")));
                let Some(pos) = pos else {
                    return Ok(None);
                };
                let mut prefix = String::new();
                for l in &lines[..pos] {
                    prefix.push_str(l.strip_prefix("    ").unwrap_or(l));
                    prefix.push('\n');
                }
                let joined = lines[pos..].join("\n");
                // The trailing `;` of the assignment statement comes off
                // the JOINED text (it lives on the LAST line — building
                // the RHS from raw line slices would carry it back in).
                let Some(stripped) = joined.trim_end().strip_suffix(';') else {
                    return Ok(None);
                };
                // Strip the `x = ` assignment prefix on the FIRST line
                // (of the de-semicolon'd text — a single-line assignment
                // `x = 1;` would otherwise keep its `;` through the
                // raw-slice path). The arm VALUE is the RHS alone.
                let mut rhs_lines: Vec<&str> = stripped.split('\n').collect();
                let Some(first_rhs) = rhs_lines[0]
                    .trim_start()
                    .strip_prefix(&format!("{rust} = "))
                else {
                    return Ok(None);
                };
                let mut rhs = first_rhs.to_string();
                for l in rhs_lines.drain(1..) {
                    rhs.push('\n');
                    rhs.push_str(l);
                }
                Ok(Some(format!("{prefix}{rhs}")))
            };
            let Some(then_body) = arm_text(&it.consequent)? else {
                return Ok(Some((decl_text, 1)));
            };
            let Some(else_body) = arm_text(alt)? else {
                return Ok(Some((decl_text, 1)));
            };
            // Arm VALUES are bare expressions — no trailing `;` (a
            // statement-form arm would make the block evaluate to `()`).
            let mut out = mid_code;
            out.push_str(&format!(
                "    let {mut_kw}{rust}: {ty} = if {cond_code} {{\n{then_body}\n    }} else {{\n{else_body}\n    }};\n"
            ));
            Ok(Some((out, ai + 1)))
        }
        LateInitAnchor::MoveDown => {
            // Declaration MOVED DOWN to the first same-level plain
            // assignment: the bare decl is dropped and
            // `x = <expr>;` becomes `let (mut) x: T = <expr>;`. Requires
            // the P7 definite-init verdict (every path initializes exactly
            // once — otherwise a moved-down let would E0384 on a path that
            // reads the JS-undefined binding before it). The verdict's
            // with_mut half answers the mut keyword (a re-write after the
            // initialization).
            // N48a-2: a declaration carrying a divorceable literal
            // initializer lives in `fold_init_decls` (the N49 dead map skips
            // foldable names, and the bare map never sees an initialized
            // declarator) — its value is the same dominance-proof mut
            // verdict, so the move-down consults it too.
            let mut defer = ctx.definite_init_ok.borrow().get(&js_name).copied();
            if defer.is_none() && deferred_init {
                defer = ctx.fold_init_decls.borrow().get(js_name.as_str()).copied();
            }
            let Some(with_mut) = defer else {
                return Ok(Some((decl_text, 1)));
            };
            let kw = if with_mut { "mut " } else { "" };
            let assign_text = super::translate_stmt(stmts[ai], ctx, scope, fields_literal)?;
            let lines: Vec<&str> = assign_text.lines().collect();
            let pos = lines
                .iter()
                .position(|l| l.trim_start().starts_with(&format!("{rust} = ")));
            let Some(pos) = pos else {
                return Ok(Some((decl_text, 1)));
            };
            // A same-level plain assignment translates as ONE statement:
            // the `x = ` line is the first (machine-generated preludes on
            // the statement, like await hoists, disqualify via pos != 0).
            if pos != 0 {
                return Ok(Some((decl_text, 1)));
            }
            let expr = lines.join("\n");
            let Some(expr) = expr.trim_end().strip_suffix(';') else {
                return Ok(Some((decl_text, 1)));
            };
            let expr = expr
                .trim_start()
                .strip_prefix(&format!("{rust} = "))
                .unwrap_or(expr.trim_start());
            let mut out = mid_code;
            out.push_str(&format!(
                "    let {kw}{rust}: {ty} = {};\n",
                expr.trim_end()
            ));
            Ok(Some((out, ai + 1)))
        }
    }
}

enum LateInitAnchor {
    /// The anchor is an if/ELSE whose both arms end in `x = ..;` — merge
    /// into `let x = if cond { .. } else { .. };`.
    IfElse,
    /// The anchor is a same-level plain `x = <expr>;` — move the
    /// declaration down onto it.
    MoveDown,
}

/// Word-boundary containment of `word` in the statement's JS source text
/// (identifiers are [A-Za-z0-9_$]).
fn source_mentions_word(ctx: &RouteCtx, s: &Statement<'_>, word: &str) -> bool {
    let text = s.span().source_text(ctx.source);
    let (bytes, wbytes) = (text.as_bytes(), word.as_bytes());
    let is_word_char = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$';
    let mut i = 0usize;
    while i + wbytes.len() <= bytes.len() {
        if &bytes[i..i + wbytes.len()] == wbytes {
            let before_ok = i == 0 || !is_word_char(bytes[i - 1]);
            let after = i + wbytes.len();
            let after_ok = after >= bytes.len() || !is_word_char(bytes[after]);
            if before_ok && after_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Scan the statement window after a bare declaration for the merge
/// anchor. `stmts[0]` is the declaration itself; the scan walks
/// `stmts[1..]`:
/// - an if/ELSE whose BOTH arms end in a plain `x = ..` assignment →
///   `Some((i, IfElse))`;
/// - the first statement mentioning `x`: a same-level plain `x = ..;`
///   statement → `Some((i, MoveDown))`; anything else (a read or a
///   compound form) → `None` (merge impossible);
/// - statements not mentioning `x` at all → safe middles, keep scanning.
fn find_late_init_anchor<'a>(
    stmts: &[&'a Statement<'a>],
    ctx: &RouteCtx,
    js_name: &str,
) -> Option<(usize, LateInitAnchor)> {
    let arm_tail_is_assign = |body: &Statement<'a>| -> bool {
        let list: Vec<&Statement<'a>> = match body {
            Statement::BlockStatement(b) => b.body.iter().collect(),
            single => vec![single],
        };
        let Some(last_i) = list
            .iter()
            .rposition(|s| !matches!(s, Statement::EmptyStatement(_)))
        else {
            return false;
        };
        let Statement::ExpressionStatement(es) = list[last_i] else {
            return false;
        };
        let Expression::AssignmentExpression(a) = &es.expression else {
            return false;
        };
        if a.operator != oxc::ast::ast::AssignmentOperator::Assign {
            return false;
        }
        matches!(
            &a.left,
            oxc::ast::ast::AssignmentTarget::AssignmentTargetIdentifier(id)
                if id.name.as_str() == js_name
        )
    };
    let is_plain_assign = |s: &Statement<'a>| -> bool {
        let Statement::ExpressionStatement(es) = s else {
            return false;
        };
        let Expression::AssignmentExpression(a) = &es.expression else {
            return false;
        };
        if a.operator != oxc::ast::ast::AssignmentOperator::Assign {
            return false;
        }
        matches!(
            &a.left,
            oxc::ast::ast::AssignmentTarget::AssignmentTargetIdentifier(id)
                if id.name.as_str() == js_name
        )
    };
    for (i, &s) in stmts.iter().enumerate().skip(1) {
        if let Statement::IfStatement(it) = s {
            if let Some(alt) = it.alternate.as_ref() {
                if arm_tail_is_assign(&it.consequent) && arm_tail_is_assign(alt) {
                    return Some((i, LateInitAnchor::IfElse));
                }
            }
        }
        if source_mentions_word(ctx, s, js_name) {
            if is_plain_assign(s) {
                return Some((i, LateInitAnchor::MoveDown));
            }
            return None;
        }
    }
    None
}
