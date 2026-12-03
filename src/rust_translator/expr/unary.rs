//! Unary-operator lowering (!x, -x, typeof...). Pure move from expr.rs.
use super::*;

pub(super) fn translate_unary(
    un: &UnaryExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    use UnaryOperator::*;
    match un.operator {
        LogicalNot => {
            let operand = translate_expr(&un.argument, ctx, scope)?;
            Ok(JsValue::new(operand.falsy(), JsType::Bool))
        }
        UnaryNegation => {
            let operand = translate_expr(&un.argument, ctx, scope)?;
            match operand.ty {
                JsType::Num => Ok(JsValue::new(format!("(-{})", operand.code), JsType::Num)),
                JsType::Float => Ok(JsValue::new(format!("(-{})", operand.code), JsType::Float)),
                // N18b: a JSON / optional-string leaf under `-` — JS
                // ToNumber(-x) parses the text (`-${amount}` inside a
                // mutation template, create_order::afterVerifyAgentFee).
                // `coerce_to_i64` is the same reading `+x` uses.
                JsType::OptStr | JsType::Json | JsType::OptJson => {
                    let code = coerce_to_i64(&operand).ok_or_else(|| {
                        TranslateError::unsupported("neg_non_num", snippet(ctx, &un.argument))
                    })?;
                    Ok(JsValue::new(format!("(-{})", code), JsType::Num))
                }
                _ => Err(TranslateError::unsupported(
                    "neg_non_num",
                    snippet(ctx, &un.argument),
                )),
            }
        }
        // JS `+x` is ToNumber. On an already-numeric operand it is the
        // identity; on a string / JSON leaf it parses (routes/79
        // `const y = +str.slice(0, 4)` feeding `new Date(y, m, ...)`).
        UnaryPlus => {
            let operand = translate_expr(&un.argument, ctx, scope)?;
            if matches!(operand.ty, JsType::Num | JsType::Float) {
                return Ok(operand);
            }
            match coerce_to_i64(&operand) {
                Some(code) => Ok(JsValue::new(code, JsType::Num)),
                None => Err(TranslateError::unsupported(
                    "unary_plus_non_num",
                    snippet(ctx, &un.argument),
                )),
            }
        }
        Typeof => {
            // L1: `typeof e` on a JsonValue (the catch binding). The corpus
            // pattern `typeof e === "string"` discriminates own string throws
            // from host Error objects (modeled as {"message": ...} objects).
            let operand = translate_expr(&un.argument, ctx, scope)?;
            // A value the translator bound as `String` IS a JS string at
            // runtime (every marshalling path funnels through `dyn_to_str`),
            // so `typeof x` is the constant "string". Corpus: `queryStatusName`
            // (`typeof statusId === "string"` then parseInt) — the ToString →
            // parseInt round-trip preserves the number, so the two branches
            // agree. Same for the other primitive shapes: a numeric binding is
            // a JS number (`statusId` after the P1.10 param promotion), a bool
            // binding is a JS boolean.
            let primitive = match operand.ty {
                JsType::Str => Some("\"string\""),
                JsType::Num | JsType::Float => Some("\"number\""),
                JsType::Bool => Some("\"boolean\""),
                _ => None,
            };
            if let Some(c) = primitive {
                return Ok(JsValue::new(c, JsType::Str));
            }
            // A dynamic-JSON projection (`typeof data["短信参数"]`,
            // `typeof params["号码类型"]`) discriminates string / object /
            // array at runtime: read the kept Value when the walk recorded
            // one, else the Option itself. `null` is JS `undefined` here —
            // both an absent key and an explicit null never satisfy the
            // corpus's `=== "string"` / `=== "object"` tests.
            let value_code = match operand.ty {
                JsType::Json | JsType::Any => Some(operand.code.clone()),
                JsType::OptJson => Some(format!(
                    "({}).clone().unwrap_or(serde_json::Value::Null)",
                    operand.code
                )),
                JsType::OptStr => match &operand.json_leaf_truthy {
                    // keep is already `(<opt>).unwrap_or(Value::Null)`.
                    Some(keep) => Some(keep.clone()),
                    None => {
                        return Ok(JsValue::new(
                            format!(
                                "(if ({0}).is_some() {{ \"string\" }} else {{ \"undefined\" }})",
                                operand.code
                            ),
                            JsType::Str,
                        ));
                    }
                },
                _ => None,
            };
            let Some(c) = value_code else {
                return Err(TranslateError::unsupported(
                    "typeof_non_json",
                    snippet(ctx, &un.argument),
                ));
            };
            Ok(JsValue::new(
                // B6c: `typeof {} === "object"` in JS covers BOTH objects and
                // arrays — the two identical `"object"` arms fold into one
                // disjunctive arm (clippy if_same_then_else on the output).
                format!(
                    "(if {c}.is_string() {{ \"string\" }} else if {c}.is_object() || {c}.is_array() {{ \"object\" }} \
                     else if {c}.is_number() {{ \"number\" }} else if {c}.is_boolean() {{ \"boolean\" }} \
                     else if {c}.is_null() {{ \"undefined\" }} else {{ \"other\" }})"
                ),
                JsType::Str,
            ))
        }
        Delete => {
            // JS `delete obj.field` — remove the key from the parent
            // object. Corpus: 数据暂存.js strips `file_map` from
            // `extra.data` before re-serializing. Lowering: mut-descend
            // the chain to the parent object, then `Map::remove` the leaf
            // key. A missing parent or key is a no-op — exactly JS delete
            // semantics (delete on a non-configurable own property returns
            // false but the corpus never inspects the result).
            // N24: prefer the TYPE-AWARE chain — a runtime key that is an
            // `Option<String>` local (`delete countMap[salesItem]`,
            // routes/118) must coerce to `&str` for `Map::remove`; the blind
            // walk records the bare identifier.
            let links_pair = member_chain_root_links_dyn(&un.argument, ctx, scope)
                .filter(|(_, l)| !l.is_empty())
                .or_else(|| member_chain_root_links(&un.argument));
            let Some((root, links)) = links_pair else {
                return Err(TranslateError::unsupported(
                    "delete_target_form",
                    snippet(ctx, &un.argument),
                ));
            };
            if !matches!(
                scope.lookup(&root),
                Some(VarKind::Extra)
                    | Some(VarKind::JsonValue)
                    | Some(VarKind::CardJson)
                    | Some(VarKind::CardJsonOwned)
            ) {
                return Err(TranslateError::unsupported(
                    "delete_target_root",
                    snippet(ctx, &un.argument),
                ));
            }
            let (parent, leaf) = links.split_at(links.len() - 1);
            let leaf_key = match &leaf[0] {
                ChainLink::Field(f) => format!("\"{}\"", f),
                // N24: the dyn walk (preferred above) already coerced the key
                // to a `&str` expression — pass it BARE (`Map::remove` takes
                // `&Q where String: Borrow<Q>`, so `&str` must not be
                // double-referenced). The blind fallback records a bare
                // identifier — type the key against the scope: an
                // `Option<String>` local coerces through as_deref, a plain
                // `String` local borrows.
                ChainLink::KeyDyn(k) => {
                    let already_coerced =
                        k.contains("as_deref") || k.contains("as_str") || k.contains(' ');
                    if already_coerced {
                        k.clone()
                    } else {
                        match scope.lookup(k) {
                            Some(VarKind::Str) => format!("&({})", k),
                            _ => format!("{}.as_deref().unwrap_or(\"\")", k),
                        }
                    }
                }
                ChainLink::Index(_) => {
                    return Err(TranslateError::unsupported(
                        "delete_index_target",
                        snippet(ctx, &un.argument),
                    ));
                }
            };
            // A `JsonValue` / `Extra` / `CardJson` local is a bare
            // `serde_json::Value`; only the mut-descend chain yields an
            // `Option<&mut Value>` that needs `.and_then`.
            // Mut-descend: `root.get_mut("a").and_then(|v| v.get_mut("b"))`
            // — the get_mut shape of `build_json_value_chain_ref_ref`.
            let base = if parent.is_empty() {
                ctx.rust_name(&root)
            } else {
                let getter = |link: &ChainLink| match link {
                    ChainLink::Field(f) => format!("\"{}\"", f),
                    ChainLink::Index(i) => format!("{}", i),
                    ChainLink::KeyDyn(k) => dyn_get_key(k),
                };
                let mut chain = format!("{}.get_mut({})", ctx.rust_name(&root), getter(&parent[0]));
                for link in &parent[1..] {
                    chain = format!("{}.and_then(|v| v.get_mut({}))", chain, getter(link));
                }
                chain
            };
            // `let _ =` — Map::remove's Option<Value> is #[must_use].
            // A bare Value has no `.and_then`; take the option locally.
            let obj_expr = if parent.is_empty() {
                format!("{base}.as_object_mut()")
            } else {
                format!("{base}.and_then(|v| v.as_object_mut())")
            };
            let code =
                format!("if let Some(obj) = {obj_expr} {{ let _ = obj.remove({leaf_key}); }}");
            // Batch3.5 alias write-through: `delete obj[key]` rooted at a JS
            // reference alias (`const obj = list[i]`) lands on the clone —
            // append the source-slot write-back (ai_gen
            // complexTypeEmptyFilter's NULL-key cleanup).
            let wb = crate::rust_translator::stmt::alias_writeback_stmt(&root, ctx);
            let code = if wb.is_empty() {
                code
            } else {
                format!("{{ {code} {wb} }}")
            };
            Ok(JsValue::new(code, JsType::Unit))
        }
        _ => Err(TranslateError::unsupported(
            format!("unary_op_{:?}", un.operator),
            snippet(ctx, &un.argument),
        )),
    }
}
