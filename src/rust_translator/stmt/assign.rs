//! Assignment lowering: the assign-stmt dispatcher, member targets, the
//! L2 assign-path walker, key segments, member assignment and value
//! marshalling. Pure move from stmt.rs; internal callers resolve via
//! the stmt re-export.
use super::*;

/// Translate an assignment expression statement (`x = expr` or `x += expr`).
///
/// The LHS must be a simple identifier already declared in scope (a `let mut`
/// local).  `=` assigns the translated RHS; `+=` on strings generates
/// `x = format!("{}{}", x, rhs)` (JS string concat).
pub(super) fn translate_assign_stmt(
    assign: &AssignmentExpression<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
) -> Result<String, TranslateError> {
    use oxc::ast::ast::AssignmentTarget;

    crate::rule_hits::hit("S2");

    // N24: `<regex>.lastIndex = expr` — the exec state cursor (routes/118
    // extractSpans). The receiver is an exec-receiver identifier, so this is
    // NOT a JSON member write: it assigns the accompanied `<re>_li` cursor
    // local. Intercept before the member-assign path.
    if assign.operator == oxc::syntax::operator::AssignmentOperator::Assign {
        if let Some(MemberExpression::StaticMemberExpression(m)) =
            member_assign_target(&assign.left)
        {
            if m.property.name.as_str() == "lastIndex" {
                if let Expression::Identifier(obj) = &m.object {
                    if ctx
                        .regex_exec_receivers
                        .borrow()
                        .contains(obj.name.as_str())
                    {
                        let rhs = crate::rust_translator::defer::resolve_expr_owned(
                            &assign.right,
                            ctx,
                            scope,
                        )?;
                        if rhs.ty != crate::rust_translator::jsvalue::JsType::Num {
                            return Err(TranslateError::unsupported(
                                "regex_lastindex_assign",
                                format!("lastIndex rhs: {}", rhs.ty.name()),
                            ));
                        }
                        return Ok(format!(
                            // Assigned-value slot: a self-parenthesized binary
                            // RHS drops its needless layer (clippy unused_parens).
                            "    {}_li = {};\n",
                            ctx.rust_name(&obj.name),
                            crate::rust_translator::expr::unwrap_outer_parens(&rhs.code)
                        ));
                    }
                }
            }
        }
    }

    // Member-target assignment on a serde_json::Value local:
    // `params["Aciton"] = "2"` / ZDOrderData.status = ZDOrderData["processFlag"].
    // serde_json::Value implements Index<&str> for mutation, and the
    // assign-through-Index form *replaces or inserts* the key (JS semantics).
    // LHS must be `local["key"]` or `local.key` with local: VarKind::JsonValue
    // and a single link; the RHS marshals to a Value via to_value.
    if let Some(member) = member_assign_target(&assign.left) {
        // P1 boundary hook #2a: the L2-5 relaxation lives on the TARGET, so
        // the retry covers the whole statement (the L1 snapshot/restore keeps
        // a failed probe side-effect free).
        let mut out =
            crate::rust_translator::defer::resolve_stmt_owned(ctx, scope, |ctx, scope| {
                translate_member_assign(member, &assign.right, assign.operator, ctx, scope)
            })?;
        // Batch3.5 alias write-through: a member write rooted at a JS
        // reference alias (`item["maxScale"] = ..` after `const item =
        // list[i]`) lands on the alias's CLONE — append the source-slot
        // write-back so the mutation reaches `list[i]` (JS in-place).
        if let Some(root) = crate::rust_translator::stmt::lvalue_root(&assign.left) {
            crate::rust_translator::stmt::append_alias_writeback(&mut out, &root, ctx);
        }
        return Ok(out);
    }

    // LHS must be a simple identifier.
    let name = match &assign.left {
        AssignmentTarget::AssignmentTargetIdentifier(id) => id.name.to_string(),
        _ => {
            return Err(TranslateError::unsupported(
                "assign_target",
                "non-identifier assignment target",
            ));
        }
    };

    // Check the variable is in scope — or is a known mutable global.
    if !scope.contains(&name) {
        // P1d: assignment to a mutable global (let/var at module scope).
        // Generate host.global_set("module:name", value_json).
        if let Some(info) = ctx.const_lookup.get(&name) {
            if info.kind == "global" {
                // P1 boundary hook #2b (assignment rhs): L1 → L2.
                let rhs =
                    crate::rust_translator::defer::resolve_expr_owned(&assign.right, ctx, scope)?;
                let val_json = rhs.to_json_value();
                return Ok(format!(
                    "    host.global_set(\"{}\", &serde_json::to_string(&{}).unwrap_or(\"null\".to_string()));\n",
                    info.code, val_json
                ));
            }
        }
        return Err(TranslateError::unsupported(
            "assign_undeclared",
            format!("{} not declared", name),
        ));
    }

    // P1 boundary hook #2b (assignment rhs): L1 → L2.
    //
    // A borrow-wise string read (`Option<&str>`, `JsValue::borrowed_str`) is
    // materialised here too: an assignment sink stores the value, so the
    // String has to be owned.
    let rhs = crate::rust_translator::defer::resolve_expr_owned(&assign.right, ctx, scope)?
        .into_opt_str();
    use oxc::syntax::operator::AssignmentOperator as AO;
    match assign.operator {
        AO::Assign => assign_plain(name, rhs, assign, ctx, scope),
        AO::Addition => assign_addition(name, rhs, ctx, scope),
        // `x &&= expr` / `x ||= expr` — JS LOGICAL assignment: the RHS is
        // evaluated and stored only when the short-circuit test holds. The
        // corpus uses `&&=` as a chained-success accumulator
        // (`saveResult &&= await save(...)`, routes/39), so the lowering is
        // an if-guarded store rather than a compound operator.
        AO::LogicalAnd | AO::LogicalOr => {
            let lhs_v = crate::rust_translator::expr::translate_identifier_name(&name, ctx, scope)?;
            let cond = match assign.operator {
                AO::LogicalAnd => lhs_v.truthy(),
                _ => format!("!({})", lhs_v.truthy()),
            };
            // N23b: normalize the stored value to the LHS's declared kind —
            // `let exist_succ_accept = false; exist_succ_accept ||= b1;`
            // (routes/46.js) declares a JSON-truthy local (widened to
            // serde_json::Value by the truthiness consumers) while the RHS
            // is a plain bool; storing it bare is an E0308.
            let lhs_kind = scope.lookup(&name);
            let val = match (lhs_kind, &rhs.ty) {
                (Some(VarKind::JsonValue), JsType::Json) => rhs.code.clone(),
                (Some(VarKind::JsonValue), _) => rhs.to_json_value(),
                _ => rhs.code.clone(),
            };
            Ok(format!(
                "    if {} {{ {} = {}; }}\n",
                cond,
                ctx.rust_name(&name),
                val
            ))
        }
        _ => Err(TranslateError::unsupported(
            "assign_op",
            format!("{:?}", assign.operator),
        )),
    }
}

/// The compound-assignment spelling of an arithmetic binary operator, for
/// the `x = x <op> n` self-referential lowering (clippy assign_op_pattern).
/// None for every non-arithmetic operator (comparisons, shifts are not
/// emitted as self-referential counters by the corpus, and `**` has no
/// compound form in Rust).
fn compound_assign_op(op: oxc::syntax::operator::BinaryOperator) -> Option<&'static str> {
    use oxc::syntax::operator::BinaryOperator as B;
    Some(match op {
        B::Addition => "+=",
        B::Subtraction => "-=",
        B::Multiplication => "*=",
        B::Division => "/=",
        B::Remainder => "%=",
        _ => return None,
    })
}

fn assign_plain(
    name: String,
    rhs: JsValue,
    assign: &AssignmentExpression<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
) -> Result<String, TranslateError> {
    // clippy assign_op_pattern: `x = x + n` on a NUMERIC local lowers to
    // the compound form `x += n` — but only when the AST proves the
    // binary's LEFT operand is exactly the target AND the slot and the
    // RHS carry the SAME numeric kind (Num/Num, Float/Float). The
    // mixed-kind arms below (Num<-Float demote, Float<-Num promote)
    // are load-bearing coercions the compound form cannot express, and
    // a String local's `x = x + s` is JS concat with its own coercion
    // arms — neither is preempted.
    if let Expression::BinaryExpression(bin) = &assign.right {
        if let Some(compound) = compound_assign_op(bin.operator) {
            if let Expression::Identifier(id) = &bin.left {
                let same_numeric_kind = matches!(
                    (scope.lookup(&name), &rhs.ty),
                    (Some(VarKind::Num), JsType::Num) | (Some(VarKind::Float), JsType::Float)
                );
                if id.name.as_str() == name && same_numeric_kind {
                    let right_v =
                        crate::rust_translator::defer::resolve_expr_owned(&bin.right, ctx, scope)?;
                    // The operand must carry the same kind as the binary
                    // result; a mixed operand (OptNum, say) keeps the plain
                    // store so the generic arms apply their coercions.
                    // B1: an INTEGER LITERAL operand on a Float slot is the
                    // one mixed kind that is safe to promote in place —
                    // `x = x + 1` on a float local lowers to `x += 1_f64`
                    // (clippy manual_impl_assign_pattern on the plain form).
                    let integral_lit = !right_v.code.is_empty()
                        && right_v.code.chars().all(|c| c.is_ascii_digit());
                    let promotable_literal =
                        rhs.ty == JsType::Float && right_v.ty == JsType::Num && integral_lit;
                    if right_v.ty == rhs.ty || promotable_literal {
                        let right_code = if right_v.ty == rhs.ty {
                            crate::rust_translator::expr::unwrap_outer_parens(&right_v.code)
                                .to_string()
                        } else {
                            format!("{}_f64", right_v.code)
                        };
                        return Ok(format!(
                            "    {} {} {};\n",
                            ctx.rust_name(&name),
                            compound,
                            right_code
                        ));
                    }
                }
            }
        }
    }
    // Simple assignment: `x = expr`.
    // The Rust type is already known from the declaration; we emit
    // `x = rhs;` — the compiler checks type compatibility. A Str
    // local declared as String gets `.to_string()` on literal
    // assignments (`operation = "修改一客一案"`); format!/owned
    // expressions pass through unchanged.
    //
    // N22e: a `Vec<String>` local assigned a JSON member chain —
    // the chain read collapsed to a string leaf, but the runtime
    // value is an array (`prodAttrInfoDtlList =
    // itemProd.attrInfoList`, routes/47). Recover the array shape
    // from the AST and map the elements to strings; a missing key
    // yields the empty vec (JS undefined-iteration semantics).
    if matches!(scope.lookup(&name), Some(VarKind::VecStr))
        && matches!(rhs.ty, JsType::Str | JsType::OptStr)
        && !is_rust_str_literal(&rhs.code)
    {
        if let Some(arr) =
            crate::rust_translator::expr::json_array_source(&assign.right, ctx, scope)?
        {
            return Ok(format!(
                "    {} = ({}).map(|a| a.iter().map(|v| v.as_str().map(|s| s.to_string()).unwrap_or_else(|| v.to_string())).collect::<Vec<_>>()).unwrap_or_default();\n",
                ctx.rust_name(&name),
                arr
            ));
        }
    }
    // N26: a `Vec<String>` local assigned a JSON-VALUED expression —
    // the dynamic concat block (`packageCodes =
    // packageCodes.concat(validProductCodes)`, routes/77 — the
    // Json-typed result mixes Value strings). Map the elements back
    // to strings; a non-string scalar renders as its JSON text (the
    // JS String(v) element coercion).
    if matches!(scope.lookup(&name), Some(VarKind::VecStr))
        && matches!(rhs.ty, JsType::Json | JsType::JsonVec)
    {
        let elem_map =
            "|__v| __v.as_str().map(|s| s.to_string()).unwrap_or_else(|| __v.to_string())";
        let src = match rhs.ty {
            JsType::JsonVec => format!("({})", rhs.code),
            _ => format!("({}).as_array().cloned().unwrap_or_default()", rhs.code),
        };
        return Ok(format!(
            "    {} = {}.into_iter().map({elem_map}).collect::<Vec<String>>();\n",
            ctx.rust_name(&name),
            src
        ));
    }
    let assign_code = match (scope.lookup(&name), &rhs.ty) {
        // P3-3b: a boundary-struct slot receives its boundary-row await —
        // the value is already `Option<S_..>`; store it directly (no Value
        // round-trip). Anything else cannot compile into the slot; fail
        // closed at emission rather than deferring to rustc.
        (Some(VarKind::BoundaryStruct { .. }), JsType::OptStruct) => rhs.code.clone(),
        (Some(VarKind::BoundaryStruct { .. }), ty) => {
            return Err(TranslateError::unsupported(
                "assign_boundary_slot",
                format!("{name} = {} (boundary-struct slot)", ty.name()),
            ));
        }
        // L7-null: `custCodes = [custCode]` — box each element into
        // the Value list the binding was promoted to. The literal
        // translates as a Vec<String> (VecStr) or a `&[&str; N]`
        // slice (StrArr) depending on the element mix — the element
        // clone differs (`&String` vs `&&str`, N27: `&&str.clone()`
        // yields `&str`, not `String`), so split the arms.
        (Some(VarKind::JsonVec), JsType::VecStr) => {
            // N27 sibling: a VecStr literal may carry BORROWED members
            // (`vec!["lit", &var]` — the literal.rs unification borrows
            // String/OptStr elements standing next to literals).
            // `s.clone()` on `&&str` yields `&str`, not `String`;
            // `(*s).to_string()` handles both `&String` and `&&str`
            // element shapes.
            format!(
                "({}).iter().map(|s| serde_json::Value::String((*s).to_string())).collect::<Vec<_>>()",
                rhs.code
            )
        }
        (Some(VarKind::JsonVec), JsType::StrArr) => {
            // An EMPTY literal (`ccRecipients = []`) carries no
            // element type — `.iter()` on `&[_; 0]` cannot infer.
            if rhs.code.trim() == "&[]" {
                "Vec::new()".to_string()
            } else {
                format!(
                    "({}).iter().map(|s| serde_json::Value::String((*s).to_string())).collect::<Vec<_>>()",
                    crate::rust_translator::expr::strip_slice_amp(&rhs.code)
                )
            }
        }
        // `custCodes = await func019(...)` — the by-name call
        // returns a Dynamic; take its array shape as the list.
        (Some(VarKind::JsonVec), JsType::Json) | (Some(VarKind::JsonVec), JsType::Any) => {
            format!("({}).as_array().cloned().unwrap_or_default()", rhs.code)
        }
        (Some(VarKind::Str), JsType::Str) if is_rust_str_literal(&rhs.code) => {
            format!("{}.to_string()", rhs.code)
        }
        // Str = OptStr: unwrap_or_default() (e.g. verifyCode = await redisGet(key)).
        // N24: clone — the Option local may be read again by later
        // statements (`yucunName = name; ... dixiaoName = name;`,
        // routes/118 L634-643); a move E0382s there.
        (Some(VarKind::Str), JsType::OptStr) => {
            format!("{}.clone().unwrap_or_default()", rhs.code)
        }
        // OptStr = Str: wrap in Some() (e.g. stay_time = JSON.stringify(...))
        // A bare `&str` literal needs an owned String (`Some("x")`
        // would bind Option<&str>).
        (Some(VarKind::OptStr), JsType::Str) if is_rust_str_literal(&rhs.code) => {
            format!("Some({}.to_string())", rhs.code)
        }
        (Some(VarKind::OptStr), JsType::Str) => {
            // N22e: a bare-identifier RHS is a local `String` — clone
            // it. JS assignment copies, and the source local is
            // frequently read again (create_intenorder
            // `idcardF = dest` before `dest` is pushed onward);
            // a move E0382s. An expression RHS is already fresh.
            if is_bare_identifier(&rhs.code) {
                format!("Some(({}).clone())", rhs.code)
            } else {
                format!("Some({})", rhs.code)
            }
        }
        // JsonLeaf var = Str: the local is Option<String> (the leaf's
        // string extraction) but JS assigns a plain string
        // (control_address_gps `gps = split[1] + "," + split[0]`).
        // The Option only encodes "absent"; a computed string is
        // always present. Same wrapping as OptStr above.
        (Some(VarKind::JsonLeaf { .. }), JsType::Str) if is_rust_str_literal(&rhs.code) => {
            format!("Some({}.to_string())", rhs.code)
        }
        (Some(VarKind::JsonLeaf { .. }), JsType::Str) => {
            if is_bare_identifier(&rhs.code) {
                format!("Some(({}).clone())", rhs.code)
            } else {
                format!("Some({})", rhs.code)
            }
        }
        // OptNum = Num: wrap in Some()
        (Some(VarKind::OptNum), JsType::Num) => {
            format!("Some({})", rhs.code)
        }
        // N21/G1: an OPTIONAL list assigned a list — the Option
        // wrapper is kept (`productNameList = [..]`,
        // routes/189.js).
        (Some(VarKind::OptStrArr), JsType::VecStr) => {
            format!("Some({})", rhs.code)
        }
        (Some(VarKind::OptStrArr), JsType::StrArr) => {
            format!("Some(({} as &[&str]).to_vec())", rhs.code)
        }
        (Some(VarKind::OptStrArr), JsType::JsonVec) => {
            format!("Some({})", rhs.code)
        }
        // OptStr = OptStr: JS copies; a bare-identifier RHS is a
        // local the body reads again (routes/47
        // `correspondence_address = realnameCertAddress` then
        // `cert_address = realnameCertAddress`) — clone, or the
        // first assign moves out of an Option (E0382).
        (Some(VarKind::OptStr), JsType::OptStr) if is_bare_identifier(&rhs.code) => {
            format!("({}).clone()", rhs.code)
        }
        // JsonLeaf var = OptStr: same copy semantics — the leaf local
        // is Option<String> and the RHS local is read again.
        (Some(VarKind::JsonLeaf { .. }), JsType::OptStr) if is_bare_identifier(&rhs.code) => {
            format!("({}).clone()", rhs.code)
        }
        // OptStr = Json: extract the string leaf from a Value
        // (`lastWaybillCode = orderDataGetLatestWaybill(...)?.waybill_code`
        // — the by-name call result is a Value; null/missing maps to
        // None like JS undefined).
        (Some(VarKind::OptStr), JsType::Json) => {
            format!("{}.as_str().map(|s| s.to_string())", rhs.code)
        }
        // JsonLeaf var = Json: a Value-leaf local reassigned from a
        // helper-call result (4.js orderType = getOrderType(order)) —
        // same string-leaf extraction.
        (Some(VarKind::JsonLeaf { .. }), JsType::Json) => {
            format!("{}.as_str().map(|s| s.to_string())", rhs.code)
        }
        // Str var = Json: JS assigns an object into a string-declared
        // local and stringifies later (45.js remark = {...} then
        // JSON.stringify(JSON.stringify(remark))) — serialize now.
        (Some(VarKind::Str), JsType::Json) => {
            format!("serde_json::to_string(&{}).unwrap_or_default()", rhs.code)
        }
        // Str var = OptStr: null/undefined coerces to "".
        (Some(VarKind::Str), JsType::OptJson) => {
            format!(
                "{}.as_ref().and_then(|v| v.as_str()).unwrap_or(\"\").to_string()",
                rhs.code
            )
        }
        // Float var = Num: promote (x = out_province / all_province
        // where the division was integer-typed).
        (Some(VarKind::Float), JsType::Num) => {
            crate::rust_translator::expr::as_f64_paren(&rhs.code)
        }
        // Num var = Float: demote (73.js day1 = (a - b) / 86400000 —
        // the f64 division truncates back into the integer local).
        (Some(VarKind::Num), JsType::Float) => {
            format!("({} as i64)", rhs.code)
        }
        // OptNum = Json: extract the number leaf from a Value.
        (Some(VarKind::OptNum), JsType::Json) => {
            format!("{}.as_i64()", rhs.code)
        }
        // Num = OptJson / Json: JS `x = obj?.num` on a number local —
        // null/missing coerces to 0 via unwrap_or.
        (Some(VarKind::Num), JsType::OptJson) => {
            format!("{}.and_then(|v| v.as_i64()).unwrap_or(0)", rhs.code)
        }
        (Some(VarKind::Num), JsType::Json) => {
            format!("{}.as_i64().unwrap_or(0)", rhs.code)
        }
        // Float var = Json: a hoisted numeric helper returns its f64
        // wrapped in a Value (the unified Vec<Value> helper
        // signature) — `result = add(result, parseFloat(..))` in an
        // accumulator loop (ai_gen getPrestoreMoney*). Extract the
        // number; a non-numeric Value is JS NaN under arithmetic.
        (Some(VarKind::Float), JsType::Json) => {
            format!("{}.as_f64().unwrap_or(f64::NAN)", rhs.code)
        }
        // Num var = OptNum: JS `x = order.agent_pay?.pay_amount`
        // (routes/11) puts a number OR undefined into a number slot.
        // The corpus guards every consumer (the absent case is
        // falsy, and 0 is falsy the same way), so the missing case
        // lowers to 0 — the established OptNum fallback.
        (Some(VarKind::Num), JsType::OptNum) => {
            format!("{}.unwrap_or(0)", rhs.code)
        }
        // Num var = OptStr leaf: `leadCount =
        // queryReports?.q?.[0]?.lead_count` (create_workbench531 —
        // the selection marks the field `@to_int`) and
        // `status_id = _status_id`. The slot is numeric, so read
        // the number from the kept Value chain — coerce_to_i64
        // prefers `keep.as_i64()` (the string extraction would be
        // a runtime lie for a numeric leaf).
        (Some(VarKind::Num), JsType::OptStr) => crate::rust_translator::expr::coerce_to_i64(&rhs)
            .ok_or_else(|| {
            TranslateError::unsupported(
                "assign_num_from_leaf",
                format!("{} = {}", name, rhs.ty.name()),
            )
        })?,
        // Bool var = JSON value: `isJdOutRange = resultMsg &&
        // JSON.parse(resultMsg)?.needRetry` (routes/178) — the slot
        // is bool from its other assignments, so the JSON leaf
        // coerces through JS truthiness at the assignment.
        (Some(VarKind::Bool), JsType::Json)
        | (Some(VarKind::Bool), JsType::OptJson)
        | (Some(VarKind::Bool), JsType::OptStr) => rhs.truthy(),
        // JsonValue var = typed value: JS is loosely typed —
        // `store = order.myself?.agent_subject` (Option<String>)
        // into a `storeMap[key]` Value local serializes to JSON
        // (missing -> Null), keeping the local's declared type.
        (Some(VarKind::JsonValue), ty)
            if !matches!(ty, JsType::Json | JsType::Any | JsType::Unit) =>
        {
            rhs.to_json_value()
        }
        // OptStr var = Num: `followUpTime = now` where `now` is the
        // lowered `new Date()` timestamp — stringify (JS mixes the
        // Date into a string-typed local; host.diff re-parses it).
        // N26: parenthesize — a Num rhs may END IN A CAST
        // (`Math.floor(x)` lowers to `(...).floor() as i64`), and
        // `cast.to_string()` is a syntax error.
        (Some(VarKind::OptStr), JsType::Num) => {
            format!("Some(({}).to_string())", rhs.code)
        }
        // Same slot, float rhs (Batch4 #2: routes/派生子订单
        // `stay_time = Number(rule.stay_time) * HOUR_MS` — the local was
        // declared `null`, so it is an Option<String>; the later reads parse
        // it back to f64 and `Display` of an integral f64 has no `.0`).
        (Some(VarKind::OptStr), JsType::Float) => {
            format!("Some(({}).to_string())", rhs.code)
        }
        // JsonLeaf var = Num: a JSON string-leaf local reassigned from
        // a number (`kuCount = kuCount ? parseInt(kuCount) : 0`,
        // routes/176+177). The Rust local is `Option<String>`; JS
        // coerces the number back into the same slot, so stringify and
        // re-wrap — mirroring the OptStr arm above.
        (Some(VarKind::JsonLeaf { .. }), JsType::Num) => {
            format!("Some(({}).to_string())", rhs.code)
        }
        // Same slot, float rhs — mirrors the OptStr/Float arm above.
        (Some(VarKind::JsonLeaf { .. }), JsType::Float) => {
            format!("Some(({}).to_string())", rhs.code)
        }
        // Str var = Float: Batch4 #2. A local the `str_var_hints` scan retyped
        // to String (`routes/182 lead_target_rate`, initialised from
        // `x ? parseFloat(..) : 0.00` and later overwritten with
        // `.toFixed(2)`) receives a float expression here. The retype means
        // every use is a string sink (template interpolation / GraphQL text),
        // so stringify — `Display` of an integral f64 carries no trailing
        // `.0`.
        (Some(VarKind::Str), JsType::Float) => {
            format!("({}).to_string()", rhs.code)
        }
        // Str var = Num: JS lets a string local BECOME a number
        // (`if (typeof statusId === "string") statusId =
        // parseInt(statusId)`), after which every `===` against it
        // compares numbers. The Rust local is a `String`, so
        // stringifying here would keep the assignment compiling while
        // silently changing those comparisons — reject instead of
        // guessing (the corpus sample lives in `man_set_status`, whose
        // entry is gated for other reasons anyway).
        (Some(VarKind::Str), JsType::Num) => {
            return Err(TranslateError::unsupported(
                "assign_str_from_num",
                format!("{name} = number"),
            ));
        }
        // Num/Float var = Str: the mirror image. JS puts a string in
        // a slot that held a number (`x = 0.0; x = (a / b).toFixed(2)`),
        // after which the value IS a string. A numeric Rust local
        // cannot hold it, and stringifying the assignment would
        // silently change every later numeric use, so reject — the
        // `str_var_hints` pre-scan already retypes the plain
        // "numeric literal initializer, only string assignments"
        // shape, so reaching here means the variable is used as a
        // number somewhere too.
        (Some(VarKind::Num) | Some(VarKind::Float), JsType::Str) => {
            return Err(TranslateError::unsupported(
                "assign_num_from_str",
                format!("{name} = string"),
            ));
        }
        // JsonValue var = Json LOCAL: JS copies the reference; the
        // Rust Value local must not move out of its slot (the source
        // is read afterwards — routes/182 `list = lrange` then
        // `lrange.length`). A freshly built temporary is consumed
        // directly (cloning it would be a dead deep copy).
        (Some(VarKind::JsonValue), JsType::Json)
            if crate::rust_translator::jsvalue::is_rust_identifier(&rhs.code) =>
        {
            format!("{}.clone()", rhs.code)
        }
        _ => rhs.code.clone(),
    };
    // clippy unused_parens: a self-parenthesized RHS (binary / strict_eq /
    // fold / ternary output) passes BARE in the assignment slot.
    let assign_code = crate::rust_translator::expr::unwrap_outer_parens(&assign_code).to_string();
    Ok(format!("    {} = {};\n", ctx.rust_name(&name), assign_code))
}

fn assign_addition(
    name: String,
    rhs: JsValue,
    ctx: &RouteCtx,
    scope: &mut Scope,
) -> Result<String, TranslateError> {
    // `x += rhs` — JS semantics: if x is string, concat; if num, add.
    let lhs_kind = scope.lookup(&name).cloned();
    match (&lhs_kind, &rhs.ty) {
        (Some(VarKind::Str), _) | (Some(VarKind::OptStr), _) => {
            let is_opt = matches!(lhs_kind, Some(VarKind::OptStr));
            let lhs = JsValue::new(
                ctx.rust_name(&name),
                match lhs_kind {
                    Some(VarKind::Str) => JsType::Str,
                    Some(VarKind::OptStr) => JsType::OptStr,
                    _ => JsType::Any,
                },
            );
            let lhs_s = lhs.coerce_str().unwrap_or_else(|| ctx.rust_name(&name));
            let rhs_s = rhs.coerce_str().ok_or_else(|| {
                TranslateError::unsupported(
                    "assign_add_type",
                    format!("{} += {}", lhs.ty.name(), rhs.ty.name()),
                )
            })?;
            // N19/G1: an OPTIONAL string accumulator keeps its
            // `Option` shape (`stay_time += random() * 30 * MINUTE`,
            // routes/派生子订单.js — JS turns the slot into a
            // string, exactly what the concatenation does).
            let lhs_d = crate::rust_translator::expr::display_arg(&lhs_s);
            let rhs_d = crate::rust_translator::expr::display_arg(&rhs_s);
            // B5c pass 2: a nested concat operand merges into the outer
            // format! (format_in_format_args); scanner rejection keeps
            // the nested emission.
            let value = crate::rust_translator::expr::concat_format(&[&lhs_d, &rhs_d])
                .unwrap_or_else(|| format!("format!(\"{{}}{{}}\", {}, {})", lhs_d, rhs_d));
            let value = if is_opt {
                format!("Some({})", value)
            } else {
                value
            };
            Ok(format!(
                "    {} = {};\n",
                ctx.rust_name(&name),
                crate::rust_translator::expr::unwrap_outer_parens(&value)
            ))
        }
        (Some(VarKind::Num), JsType::Num) => Ok(format!(
            "    {} += {};\n",
            ctx.rust_name(&name),
            crate::rust_translator::expr::unwrap_outer_parens(&rhs.code)
        )),
        // `power += parseInt(cs[i]) * PowerList[i]` (util.js isIDCard) —
        // a Num accumulator fed a Float addend. JS keeps the slot a
        // Number; the i64 model rounds through f64 exactly as the JS
        // arithmetic would for integral operands. NaN saturates to 0 in
        // the i64 model (the corpus feeds digit strings, never NaN here).
        (Some(VarKind::Num), JsType::Float) => Ok(format!(
            "    {} = ({} as f64 + {}) as i64;\n",
            ctx.rust_name(&name),
            ctx.rust_name(&name),
            crate::rust_translator::expr::unwrap_outer_parens(&rhs.code)
        )),
        // N19/G1: a NUMBER accumulator plus a JSON-sourced leaf
        // (`sumWeight += item.weight` over a parsed config array,
        // routes/178.js). JS adds the numbers; the leaf's static
        // type is a string, so read the number out of the kept
        // Value (`coerce_to_i64` knows both shapes).
        (Some(VarKind::Num), JsType::OptStr | JsType::Json | JsType::OptJson) => {
            let code = crate::rust_translator::expr::coerce_to_i64(&rhs).ok_or_else(|| {
                TranslateError::unsupported("assign_add_type", format!("num += {}", rhs.ty.name()))
            })?;
            Ok(format!(
                "    {} += {};\n",
                ctx.rust_name(&name),
                crate::rust_translator::expr::unwrap_outer_parens(&code)
            ))
        }
        // Float accumulator: `totalAmount += parseFloat(...)` —
        // f64 += f64. A Num RHS promotes to f64.
        (Some(VarKind::Float), JsType::Float) => Ok(format!(
            "    {} += {};\n",
            ctx.rust_name(&name),
            crate::rust_translator::expr::unwrap_outer_parens(&rhs.code)
        )),
        (Some(VarKind::Float), JsType::Num) => Ok(format!(
            "    {} += {};\n",
            ctx.rust_name(&name),
            crate::rust_translator::expr::as_f64(&rhs.code)
        )),
        // N18b: a JSON-slot local accumulating TEXT (`genText +=
        // "<h>" + row[j] + "</h>"`, routes/118). JS coerces the slot
        // to a string and concatenates — the same reading the OptStr
        // arm uses, with the slot held as `serde_json::Value`.
        (
            Some(VarKind::JsonValue),
            JsType::Str | JsType::OptStr | JsType::Num | JsType::Float | JsType::Bool,
        ) => {
            let lhs_s = format!(
                "match &{n} {{ serde_json::Value::String(s) => s.clone(), other => other.to_string() }}",
                n = ctx.rust_name(&name)
            );
            let rhs_s = rhs.coerce_str().ok_or_else(|| {
                TranslateError::unsupported("assign_add_type", format!("json += {}", rhs.ty.name()))
            })?;
            let rhs_d = crate::rust_translator::expr::display_arg(&rhs_s);
            let fmt_out = crate::rust_translator::expr::concat_format(&[&lhs_s, &rhs_d])
                .unwrap_or_else(|| format!("format!(\"{{}}{{}}\", {}, {})", lhs_s, rhs_d));
            Ok(format!(
                "    {n} = serde_json::Value::String({fmt});\n",
                n = ctx.rust_name(&name),
                fmt = fmt_out,
            ))
        }
        // N18b: a JSON-LEAF local (a string extraction of a JSON
        // chain) accumulating text — `x += "..."` is a plain string
        // append on the local (`generateSmsParam`, remind_task).
        (
            Some(VarKind::JsonLeaf { .. }),
            JsType::Str | JsType::OptStr | JsType::Num | JsType::Float | JsType::Bool,
        ) => {
            let rhs_s = rhs.coerce_str().ok_or_else(|| {
                TranslateError::unsupported(
                    "assign_add_type",
                    format!("json-leaf += {}", rhs.ty.name()),
                )
            })?;
            let lhs_s = format!(
                "{n}.as_deref().unwrap_or_default()",
                n = ctx.rust_name(&name)
            );
            let rhs_d = crate::rust_translator::expr::display_arg(&rhs_s);
            let fmt_out = crate::rust_translator::expr::concat_format(&[&lhs_s, &rhs_d])
                .unwrap_or_else(|| format!("format!(\"{{}}{{}}\", {}, {})", lhs_s, rhs_d));
            Ok(format!(
                "    {n} = Some({fmt});\n",
                n = ctx.rust_name(&name),
                fmt = fmt_out,
            ))
        }
        _ => Err(TranslateError::unsupported(
            "assign_add_type",
            format!(
                "{} += {} [{}]",
                lhs_kind.map(|k| format!("{:?}", k)).unwrap_or("?".into()),
                rhs.ty.name(),
                name
            ),
        )),
    }
}

/// AssignmentTarget disambiguation helper for translate_assign_stmt.
///
/// oxc's `#[ast]` inheritance macro FLATTENS the inherited variants into
/// the enum itself and provides `as_member_expression()` — returns the
/// member shape when the LHS is `x["k"]` / `x.k`; None otherwise
/// (identifier/pattern targets).
pub(super) fn member_assign_target<'a>(
    t: &'a AssignmentTarget<'a>,
) -> Option<&'a MemberExpression<'a>> {
    t.as_member_expression()
}

/// L2-5: flatten a member-assignment TARGET into
/// `(root identifier, index segments, first segment is an index)`.
///
/// `signingParam.extraData[item.Key] = v` ->
///   `("signingParam", ["\"extraData\"", "&((item.Key)...)"], false)`
/// `pushAIValue[index].ai_status = v` ->
///   `("pushAIValue", ["(index as usize)", "\"ai_status\""], true)`
///
/// Every segment is already a Rust index operand (string literal, `&(expr)`,
/// or `(expr as usize)`), so the caller only has to join them as `[seg]`.
/// Returns `None` for targets that are not a member chain rooted at a bare
/// identifier (private fields, parenthesized non-member roots, ...); those
/// keep their L1 error.
pub(super) fn l2_assign_path<'a>(
    member: &'a MemberExpression<'a>,
    ctx: &RouteCtx,
    scope: &mut Scope,
) -> Option<(String, Vec<String>, bool)> {
    let mut segs: Vec<String> = Vec::new();
    // Whether the segment ADJACENT TO THE ROOT indexes a list (numeric) rather
    // than a map (string key) — i.e. whether the root is entered as `root[i]`.
    // Initialised from the outermost link so a depth-1 path (`x[0] = v`) is
    // classified too, then overwritten on every push (the last push is the one
    // next to the identifier).
    let mut root_is_index = false;

    let mut cursor: &Expression<'a> = match member {
        MemberExpression::StaticMemberExpression(m) => {
            segs.push(format!("\"{}\"", m.property.name));
            &m.object
        }
        MemberExpression::ComputedMemberExpression(m) => {
            let (seg, is_index) = assign_key_segment(&m.expression, ctx, scope)?;
            root_is_index = is_index;
            segs.push(seg);
            &m.object
        }
        MemberExpression::PrivateFieldExpression(_) => return None,
    };

    loop {
        match cursor {
            Expression::Identifier(id) => {
                segs.reverse();
                return Some((id.name.to_string(), segs, root_is_index));
            }
            Expression::StaticMemberExpression(m) => {
                segs.push(format!("\"{}\"", m.property.name));
                cursor = &m.object;
            }
            Expression::ComputedMemberExpression(m) => {
                let (seg, is_index) = assign_key_segment(&m.expression, ctx, scope)?;
                root_is_index = is_index;
                segs.push(seg);
                cursor = &m.object;
            }
            Expression::ParenthesizedExpression(p) => cursor = &p.expression,
            _ => return None,
        }
    }
}

/// One index operand of an L2-5 assignment path, plus whether it indexes a
/// list (numeric) rather than a map (string key).
///
/// The operand is emitted verbatim between brackets, so it carries its own
/// reference: `"lit"` / `0` for literals, `&(expr)` for runtime string keys
/// (the same `&(key)` convention the L1 dynamic-key assignment uses), and
/// `(expr as usize)` for runtime numeric keys.
pub(super) fn assign_key_segment(
    expr: &Expression<'_>,
    ctx: &RouteCtx,
    scope: &mut Scope,
) -> Option<(String, bool)> {
    match expr {
        Expression::StringLiteral(s) => Some((format!("\"{}\"", s.value), false)),
        Expression::NumericLiteral(lit) => Some((format!("{}", lit.value as i64), true)),
        _ => {
            let key_v = crate::rust_translator::expr::translate_expr(expr, ctx, scope).ok()?;
            let code = crate::rust_translator::expr::dynamic_key_code(&key_v, true)?;
            match key_v.ty {
                crate::rust_translator::jsvalue::JsType::Num => Some((code, true)),
                _ => Some((format!("&({code})"), false)),
            }
        }
    }
}

/// `local["key"] = expr` / `local.key = expr` where `local` is a
/// `serde_json::Value` (VarKind::JsonValue).
///
/// Rust: serde_json::Value's `IndexMut`-like `v["key"] = Value::String(...)`
/// inserts-or-replaces exactly like JS property assignment. The key must be
/// a string literal (corpus form); the RHS marshals to a Value:
/// - Str literal / format! -> Value::String(...)
/// - OptStr (e.g. another `.get("k")...` read) -> None maps to Value::Null
///   (JS `x.a = x.b` with b undefined stores undefined; JSON null is the
///   closest serializable equivalent — and matches how reads treat missing).
/// - Json -> pass the Value through
/// - Num / Bool / arrays -> serde_json::to_value
///
/// Only `=` is supported (`+=` on a JSON property is not in the corpus).
///
/// An N-level member target (`signingParam.extraData[item.Key] = v`,
/// `pushAIValue[i].ai_status = v`, `iccids[i].objectName = v`) lowers to a
/// bracketed `IndexMut` path — `root["extraData"][&(k)] = v;` — for every
/// identifier-rooted path, not just under the L2 retry: serde_json's
/// `IndexMut` inserts missing object keys (and auto-vivifies a null slot into
/// an object/array), which is exactly the JS semantics of assigning to a fresh
/// property. A single-link target emits the same code the dedicated single-link
/// arms below would, so promoting this path changed nothing for them.
pub(super) fn translate_member_assign(
    member: &MemberExpression<'_>,
    right: &Expression<'_>,
    operator: AssignmentOperator,
    ctx: &RouteCtx,
    scope: &mut Scope,
) -> Result<String, TranslateError> {
    use oxc::syntax::operator::AssignmentOperator as AO;

    // Batch7（2026-11-11 语料更新）：`extraInfo["首次走访时间"] ||= visitDate`
    // 一族 —— JS 逻辑复合赋值落在 JSON 成员槽上（routes/73问卷填写、
    // 保存打卡记录、创建走访计划）。语义按位 lowering：
    //   ||=  槽位 falsy（缺失/null/""/0/false）→ 写入；
    //   &&=  槽位 truthy → 写入；
    //   ??=  槽位为 null/undefined（缺失按 undefined）→ 写入。
    // 仅接受字符串字面量键（语料形态）；写回复用 IndexMut 路径，读取走
    // `.get()` 链 + json_to_js_bool（与宿主真值口径一致）。
    if matches!(
        operator,
        AO::LogicalOr | AO::LogicalAnd | AO::LogicalNullish
    ) {
        if let Some((root, segs, first_is_index)) = l2_assign_path(member, ctx, scope) {
            let root_kind = scope.lookup(&root);
            let json_root = matches!(
                root_kind,
                Some(VarKind::JsonValue)
                    | Some(VarKind::Extra)
                    | Some(VarKind::JsonVec)
                    | Some(VarKind::CardJson)
                    | Some(VarKind::CardJsonOwned)
            );
            let root_ok =
                json_root && (!matches!(root_kind, Some(VarKind::JsonVec)) || first_is_index);
            // Only STRING-LITERAL keys build a `.get()` read chain; a dynamic
            // key keeps the sharp reject below.
            let all_lit =
                !segs.is_empty() && segs.iter().all(|s| s.starts_with('"') && s.ends_with('"'));
            if root_ok && all_lit {
                let rhs = crate::rust_translator::expr::translate_expr(right, ctx, scope)?;
                let value_code = marshal_assign_value(&rhs, &root)?;
                let root_name = ctx.rust_name(&root);
                let path: String = segs.iter().map(|s| format!("[{s}]")).collect();
                let mut read = format!("{root_name}.get({})", segs[0]);
                for s in &segs[1..] {
                    read = format!("{read}.and_then(|v| v.get({s}))");
                }
                read = format!("{read}.unwrap_or(&serde_json::Value::Null)");
                // N48d: `read` is already `&Value` (unwrap_or(&Null)) —
                // re-borrowing it was needless_borrow (routes/1056a,
                // /73, /c06fe `extraInfo["首次走访时间"] ||= ...`).
                let cond = match operator {
                    AO::LogicalOr => format!("!json_to_js_bool({read})"),
                    AO::LogicalAnd => format!("json_to_js_bool({read})"),
                    _ => format!("{read}.is_null()"),
                };
                return Ok(format!(
                    "    if {cond} {{ {root_name}{path} = {value_code}; }}\n"
                ));
            }
        }
        // Non-JSON-rooted or dynamic-key compound targets keep falling
        // through to the sharp reject below.
    }

    if operator != AO::Assign {
        return Err(TranslateError::unsupported(
            "assign_member_op",
            format!("{:?} on member target", operator),
        ));
    }

    // JSON lvalue path: a root identifier plus any number of `[k]` / `.f`
    // links. Tried first because it is the general case; the single-link arms
    // below are its specialisations (kept so their error messages stay sharp
    // for genuinely unassignable targets).
    if let Some((root, segs, first_is_index)) = l2_assign_path(member, ctx, scope) {
        let root_kind = scope.lookup(&root);
        let json_root = matches!(
            root_kind,
            Some(VarKind::JsonValue)
                | Some(VarKind::Extra)
                | Some(VarKind::JsonVec)
                // N11a: a forEach callback parameter is a borrowed element
                // (`&Value`, routes/91 `val["order_data"]["附件"] = fileObj`).
                // IndexMut works through the borrow exactly as on an owned
                // Value local. The OWNED sibling (a writes-the-element map
                // callback) enters the same IndexMut path.
                | Some(VarKind::CardJson)
                | Some(VarKind::CardJsonOwned)
        );
        // A `Vec<serde_json::Value>` root can only be entered by an index
        // (`pushAIValue[0].x`); a string-keyed first segment would not
        // compile against `Vec`.
        let root_ok = json_root && (!matches!(root_kind, Some(VarKind::JsonVec)) || first_is_index);
        if root_ok && !segs.is_empty() {
            let rhs = crate::rust_translator::expr::translate_expr(right, ctx, scope)?;
            let value_code = marshal_assign_value(&rhs, &root)?;
            let path: String = segs.iter().map(|s| format!("[{s}]")).collect();
            return Ok(format!(
                "    {}{path} = {value_code};\n",
                ctx.rust_name(&root)
            ));
        }
    }

    // Root must be a bare identifier with VarKind::JsonValue — or the two-link
    // `pair_split` form `<var>.<key>["k"]` where `<key>` names a `json` part.
    let (root, key) = match member {
        MemberExpression::ComputedMemberExpression(m) => {
            // `x.y["key"] = expr` where x is a pair_split local and y names a
            // `json` part — redirect to that split local (`<x><suffix>`).
            if let Expression::StaticMemberExpression(sm) = &m.object {
                if let Expression::Identifier(id) = &sm.object {
                    let x = id.name.to_string();
                    let split_local = match scope.lookup(&x) {
                        Some(VarKind::SplitPair { lib }) => crate::host_table::call_mapping(lib)
                            .and_then(|mp| {
                                mp.parts
                                    .iter()
                                    .find(|p| {
                                        p.kind == crate::host_table::SplitKind::Json
                                            && p.key == sm.property.name.as_str()
                                    })
                                    .map(|p| format!("{}{}", ctx.rust_name(&x), p.suffix))
                            }),
                        _ => None,
                    };
                    if let Some(local) = split_local {
                        let key = match &m.expression {
                            Expression::StringLiteral(s) => s.value.to_string(),
                            _ => {
                                return Err(TranslateError::unsupported(
                                    "assign_member_key",
                                    "computed member key not a string literal",
                                ));
                            }
                        };
                        let rhs = crate::rust_translator::expr::translate_expr(right, ctx, scope)?;
                        let value_code = match rhs.ty {
                            // JS `null` (translates to "None", Any) ->
                            // Value::Null (JSON null).
                            JsType::Any if rhs.code == "None" => {
                                "serde_json::Value::Null".to_string()
                            }
                            JsType::Str => {
                                format!("serde_json::Value::String({}.to_string())", rhs.code)
                            }
                            JsType::OptStr => format!(
                                "{}.map(|s| serde_json::Value::String(s.to_string())).unwrap_or(serde_json::Value::Null)",
                                rhs.opt_str_ref()
                            ),
                            JsType::Json => rhs.code.clone(),
                            // N21/G4: an OPTIONAL JSON value stored into a
                            // JSON slot — the absent case is JS `undefined`,
                            // which the slot carries as null.
                            JsType::OptJson => {
                                format!("{}.clone().unwrap_or(serde_json::Value::Null)", rhs.code)
                            }
                            // N19: a NUMBER / FLOAT stored into a JSON slot
                            // (`item["maxScale"] = item.weight / sumWeight`,
                            // routes/178.js). JSON numbers are f64-backed.
                            JsType::Num => format!(
                                "serde_json::Value::from({})",
                                crate::rust_translator::expr::as_f64(&rhs.code)
                            ),
                            // Batch4 #2: integral float keeps the integer JSON shape
                            // (JS one-Number identity, `as_i64()` readers).
                            JsType::Float => format!("js_number_value({})", rhs.code),
                            JsType::OptNum => {
                                format!("serde_json::Value::from({}.unwrap_or(0) as f64)", rhs.code)
                            }
                            JsType::Bool => {
                                format!("serde_json::Value::Bool({})", rhs.code)
                            }
                            _ => {
                                return Err(TranslateError::unsupported(
                                    "assign_member_value_type",
                                    format!("{} = {}", local, rhs.ty.name()),
                                ));
                            }
                        };
                        return Ok(format!("    {}[\"{}\"] = {};\n", local, key, value_code));
                    }
                }
            }
            let root = match &m.object {
                Expression::Identifier(id) => id.name.to_string(),
                _ => {
                    return Err(TranslateError::unsupported(
                        "assign_member_root",
                        "computed member target root not an identifier",
                    ));
                }
            };
            let key = match &m.expression {
                Expression::StringLiteral(s) => s.value.to_string(),
                // L2: runtime key — `result[itemKey] = item`. serde_json's
                // IndexMut accepts &String / &&str, insert-or-replace like JS.
                _ => {
                    let key_v =
                        crate::rust_translator::expr::translate_expr(&m.expression, ctx, scope)?;
                    // The key must reach a `&str`-ish operand. Corpus keys are
                    // a string local (Str), an optional/JSON leaf read
                    // (`file.file_name`, `scene`) whose absent value would be
                    // JS `undefined` -> ToPropertyKey "undefined", or a
                    // Vec<String> element (`item.phone_uim_serial`).
                    let key_code = match key_v.ty {
                        JsType::Str => key_v.code.clone(),
                        JsType::VecStrElem => format!("AsRef::<str>::as_ref({})", key_v.code),
                        JsType::OptStr => key_v.unwrap_str_or_empty(),
                        JsType::Json => format!("{}.as_str().unwrap_or(\"\")", key_v.code),
                        JsType::OptJson => format!(
                            "{}.as_ref().and_then(|v| v.as_str()).unwrap_or(\"\")",
                            key_v.code
                        ),
                        _ => {
                            return Err(TranslateError::unsupported(
                                "assign_member_key",
                                format!("computed member key type: {}", key_v.ty.name()),
                            ));
                        }
                    };
                    match scope.lookup(&root) {
                        Some(VarKind::JsonValue) | Some(VarKind::Extra) => {}
                        // N26: a module-global root — read-modify-write
                        // through the global store (see the static-key arm).
                        None if ctx
                            .const_lookup
                            .get(&root)
                            .is_some_and(|g| g.kind == "global") =>
                        {
                            let gk = ctx
                                .const_lookup
                                .get(&root)
                                .map(|g| g.code.clone())
                                .unwrap_or_default();
                            let rhs =
                                crate::rust_translator::expr::translate_expr(right, ctx, scope)?;
                            let value_code = marshal_assign_value(&rhs, &root)?;
                            return Ok(format!(
                                "    {{ let mut __g = host.global_get(\"{}\"); __g[&({})] = {}; host.global_set(\"{}\", &serde_json::to_string(&__g).unwrap_or(\"null\".to_string())); }}\n",
                                gk, key_code, value_code, gk
                            ));
                        }
                        _ => {
                            return Err(TranslateError::unsupported(
                                "assign_member_root_kind",
                                format!("`{}` is not a serde_json::Value local", root),
                            ));
                        }
                    }
                    let rhs = crate::rust_translator::expr::translate_expr(right, ctx, scope)?;
                    let value_code = marshal_assign_value(&rhs, &root)?;
                    return Ok(format!("    {}[&({})] = {};\n", root, key_code, value_code));
                }
            };
            (root, key)
        }
        MemberExpression::StaticMemberExpression(m) => {
            let root = match &m.object {
                Expression::Identifier(id) => id.name.to_string(),
                _ => {
                    return Err(TranslateError::unsupported(
                        "assign_member_root",
                        "static member target root not an identifier",
                    ));
                }
            };
            (root, m.property.name.to_string())
        }
        MemberExpression::PrivateFieldExpression(_) => {
            return Err(TranslateError::unsupported(
                "assign_member_root",
                "private field target",
            ));
        }
    };

    // N26: a MODULE-GLOBAL root (`let allProvinceMap = null;` at module
    // scope, control_address_include) — the value lives behind
    // `host.global_get`/`global_set`, so the write is a read-modify-write
    // block: pull the current Value, mutate the key, store it back. The
    // non-atomic window is unobservable in the corpus (JS is
    // single-threaded; the only interleaving points are awaits between
    // whole statements).
    if scope.lookup(&root).is_none() {
        if let Some(g) = ctx.const_lookup.get(&root) {
            if g.kind == "global" {
                let rhs = crate::rust_translator::expr::translate_expr(right, ctx, scope)?;
                let value_code = marshal_assign_value(&rhs, &root)?;
                return Ok(format!(
                    "    {{ let mut __g = host.global_get(\"{}\"); __g[\"{}\"] = {}; host.global_set(\"{}\", &serde_json::to_string(&__g).unwrap_or(\"null\".to_string())); }}\n",
                    g.code, key, value_code, g.code
                ));
            }
        }
    }
    // P3-3c-2 (completing writes): `<payload>.k = v` / `<payload>["k"] = v`
    // on a claimed payload struct binding. The view typed the field
    // Option-wrapped (a conditional write may never land) or at the merged
    // ty (a literal-initialized field a later write REwrites); the write
    // lowers into a struct field assignment, the value lifted by the
    // shared `payload_lift` (artifact authority + json-leaf backstop +
    // the divergence guards).
    if let Some(VarKind::PayloadStruct { name: ps }) = scope.lookup(&root) {
        let ps = ps.clone();
        // The authoritative field table is the ARTIFACT's (installed
        // process-wide before translation) — never the transport-def
        // appendix, whose registration order (decl → WRITE → call site)
        // does not exist for a write that precedes the call.
        let merged_name = ctx.payload_site_view_of(&ps).unwrap_or(ps.clone());
        // The artifact table first; a fallback-1 synth (a nested fn's
        // scope-literal claim — no artifact owner) answers through its
        // registered view map instead (Rust spellings: a裸 struct name is
        // normalized to the artifact notation for `payload_lift`).
        let table_fallback = crate::boundary_sig::transport_payload_fields(&ps).map(|vf| {
            vf.into_iter()
                .map(|(k, t)| {
                    let art = if t.starts_with("Option<")
                        || matches!(
                            t.as_str(),
                            "String" | "i64" | "f64" | "bool" | "Vec<String>"
                        ) {
                        t.clone()
                    } else if let Some(inner) =
                        t.strip_prefix("Option<").and_then(|s| s.strip_suffix('>'))
                    {
                        format!("Option<Obj({inner})>")
                    } else {
                        format!("Obj({t})")
                    };
                    (k, art)
                })
                .collect::<std::collections::BTreeMap<String, String>>()
        });
        let Some(table) =
            crate::boundary_sig::boundary_field_table(&merged_name).or(table_fallback)
        else {
            return Err(TranslateError::unsupported(
                "payload_write_unregistered",
                format!(
                    "payload struct `{ps}` of `{root}` has no field table (view `{merged_name}` \
                     neither registered nor an artifact struct)"
                ),
            ));
        };
        let Some(art_ty) = table.get(&key) else {
            return Err(TranslateError::unsupported(
                "payload_write_unknown_field",
                format!(
                    "`{root}.{key}` writes a field the struct `{merged_name}` does not carry \
                     (a completing write was never declared, or a dynamic-only key)"
                ),
            ));
        };
        let v = crate::rust_translator::expr::translate_expr(right, ctx, scope)?;
        // The Option shell: a VIEW carries the authoritative answer (it
        // decided at declaration which fields the literal did NOT spell —
        // those are Option-wrapped); a plain claim's binding covers the
        // merged struct exactly (claim == coverage checked), so its write
        // RE-writes an already-initialized field at its own ty — no wrap.
        let wrap_some = ctx
            .payload_site_view_of(&ps)
            .and_then(|_| crate::boundary_sig::transport_payload_fields(&ps))
            .and_then(|vf| vf.get(&key).cloned())
            .map(|view_ty| {
                view_ty.starts_with("Option<")
                    && view_ty
                        != crate::boundary_emit::owned_rust_ty(art_ty, &ps).unwrap_or_default()
            })
            .unwrap_or(false);
        let lift_ty = if wrap_some {
            art_ty
                .strip_prefix("Option<")
                .and_then(|s| s.strip_suffix('>'))
                .unwrap_or(art_ty.as_str())
                .to_string()
        } else {
            art_ty.clone()
        };
        let lifted =
            crate::rust_translator::expr::payload_lift(right, &v, &lift_ty, &ps, &key, ctx, scope)?;
        let value = if wrap_some {
            format!("Some({lifted})")
        } else {
            lifted
        };
        let ident = crate::boundary_emit::field_ident(&key).0;
        return Ok(format!(
            "    {}.{} = {};\n",
            ctx.rust_name(&root),
            ident,
            value
        ));
    }
    match scope.lookup(&root) {
        Some(VarKind::JsonValue) | Some(VarKind::Extra) => {}
        _ => {
            return Err(TranslateError::unsupported(
                "assign_member_root_kind",
                format!("`{}` is not a serde_json::Value local", root),
            ));
        }
    }

    // Marshal the RHS to a Value expression.
    let rhs = crate::rust_translator::expr::translate_expr(right, ctx, scope)?;
    let value_code = marshal_assign_value(&rhs, &root)?;

    Ok(format!("    {}[\"{}\"] = {};\n", root, key, value_code))
}

/// RHS -> `serde_json::Value` expression for member-target assignment
/// (shared by the static-key and dynamic-key paths).
pub(super) fn marshal_assign_value(
    rhs: &crate::rust_translator::jsvalue::JsValue,
    root: &str,
) -> Result<String, TranslateError> {
    Ok(match rhs.ty {
        JsType::Str => {
            // String literal or format!/to_string() — wrap as Value::String.
            format!(
                "serde_json::Value::String({}.to_string())",
                crate::rust_translator::expr::method_recv(&rhs.code)
            )
        }
        JsType::OptStr => {
            // Option<String> -> null when missing (JS undefined -> null).
            format!(
                "{}.map(|s| serde_json::Value::String(s.to_string())).unwrap_or(serde_json::Value::Null)",
                crate::rust_translator::expr::method_recv(&rhs.opt_str_ref())
            )
        }
        JsType::Num => format!(
            "serde_json::to_value({}).unwrap_or(serde_json::Value::Null)",
            crate::rust_translator::expr::unwrap_outer_parens(&rhs.value_arg())
        ),
        // N21: a FLOAT stored into a JSON slot (`item["orderFee"] =
        // logisticsFee`, routes/178) — JSON numbers are f64-backed.
        JsType::Float => format!(
            "serde_json::Value::from({})",
            crate::rust_translator::expr::unwrap_outer_parens(&rhs.code)
        ),
        JsType::OptNum => format!(
            "{}.map(|n| serde_json::to_value(n).unwrap_or(serde_json::Value::Null)).unwrap_or(serde_json::Value::Null)",
            crate::rust_translator::expr::method_recv(&rhs.code)
        ),
        JsType::Bool => format!(
            "serde_json::to_value({}).unwrap_or(serde_json::Value::Null)",
            crate::rust_translator::expr::unwrap_outer_parens(&rhs.value_arg())
        ),
        // JS assignment copies; a Value *local* would be moved out and a
        // second write of the same variable would not compile (order_data
        // `modifyTarget[step][f] = fieldValue; modifyItem[f] = fieldValue;`).
        // A bare identifier is cloned; a freshly built temporary is consumed
        // directly — cloning it would be dead weight.
        // N21/G4: an OPTIONAL JSON value stored into a JSON slot.
        JsType::OptJson => {
            format!("{}.clone().unwrap_or(serde_json::Value::Null)", rhs.code)
        }
        JsType::Json => {
            let ident_only = !rhs.code.is_empty()
                && rhs
                    .code
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_');
            if ident_only {
                format!("({}).clone()", rhs.code)
            } else {
                rhs.code.clone()
            }
        }
        // A fresh array assigned into a JSON slot (`allRoute[scene][k] = []`).
        // JS arrays are untyped, so both the all-string and the dynamic vec
        // serialize into `Value::Array`; `to_value` keeps the element shapes
        // (numbers stay numbers, nulls stay nulls).
        // N26: a fresh `new Set()` in a JSON slot (control_address_include
        // `allProvinceMap[provincePk] = new Set()`) — the Set lowers to a
        // deduped Vec<String>, serialized as a JSON array.
        JsType::JsonVec | JsType::VecStr | JsType::StrSet | JsType::StrArrRef => format!(
            "serde_json::to_value({}).unwrap_or(serde_json::Value::Null)",
            crate::rust_translator::expr::unwrap_outer_parens(&rhs.value_arg())
        ),
        // A literal array is a `&[..]` slice whose empty form (`&[]`) has no
        // element type of its own — pin it before serializing. The cast
        // expression is already a slice reference: the template's old outer
        // `&` re-borrowed it (clippy needless_borrows_for_generic_args).
        JsType::StrArr => format!(
            "serde_json::to_value({} as &[&str]).unwrap_or(serde_json::Value::Null)",
            rhs.code
        ),
        JsType::NumArr => format!(
            "serde_json::to_value({} as &[i64]).unwrap_or(serde_json::Value::Null)",
            rhs.code
        ),
        _ => {
            return Err(TranslateError::unsupported(
                "assign_member_value_type",
                format!("{} = {}", root, rhs.ty.name()),
            ));
        }
    })
}
