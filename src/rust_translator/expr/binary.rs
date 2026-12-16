//! Binary-operator lowering (===/!==/</+/...), the lib absent-sentinel
//! diagnostic and numeric coercion helpers. Pure move from expr.rs.
use super::*;

/// Fold a literal===literal equality when BOTH operands are known
/// compile-time string constants (the `typeof x === "string"` shape on a
/// statically-typed `x`: unary.rs folds the typeof to a type-name
/// literal, so the compare is between two literals). Identical literals
/// are `true`; different ones `false` — exactly the JS constant-truth.
/// Non-literal operands return None (the generic comparison emits).
pub(super) fn fold_literal_equality(lhs: &JsValue, rhs: &JsValue) -> Option<bool> {
    if !matches!((&lhs.ty, &rhs.ty), (JsType::Str, JsType::Str)) {
        return None;
    }
    let l = lhs.code.trim();
    let r = rhs.code.trim();
    if l.starts_with('"') && r.starts_with('"') {
        Some(l == r)
    } else {
        None
    }
}

/// Lib layer: `<param> === null` / `!== null` where the preserved Rust
/// signature declares a NON-nullable param (`seconds: i64`).
///
/// Structural lowering answers "an `i64` is never null", i.e. `!(false)` — a
/// tautology that silently kills the other branch (redis.js `redisSet` always
/// emitted SETEX). The corpus instead declares what a Rust caller passes to
/// mean "absent" (`absent_sentinels = { seconds = 0 }`), so the test lowers to
/// a real comparison: `seconds !== null` -> `seconds != 0`.
///
/// The sentinel table is empty outside lib fns, so every route/helper
/// comparison keeps the generic path below.
pub(super) fn lib_absent_sentinel_test(
    bin: &BinaryExpression<'_>,
    ctx: &RouteCtx,
) -> Option<String> {
    use BinaryOperator::*;
    if !matches!(
        bin.operator,
        StrictEquality | StrictInequality | Equality | Inequality
    ) {
        return None;
    }
    let sentinels = ctx.lib_sentinels.borrow();
    if sentinels.is_empty() {
        return None;
    }
    let (id, other) = match (&bin.left, &bin.right) {
        (Expression::Identifier(id), other) => (id, other),
        (other, Expression::Identifier(id)) => (id, other),
        _ => return None,
    };
    if !crate::rust_translator::lib_fn::is_nullish(other) {
        return None;
    }
    let lit = sentinels.get(id.name.as_str())?;
    let op = match bin.operator {
        StrictEquality | Equality => "==",
        _ => "!=",
    };
    let ident = ctx.rust_name(id.name.as_str());
    // A literal empty-string sentinel is `is_empty()` (clippy
    // comparison_to_empty) rather than `param == ""`.
    Some(if lit == "\"\"" {
        if op == "==" {
            format!("{}.is_empty()", ident)
        } else {
            format!("!{}.is_empty()", ident)
        }
    } else {
        format!("({ident} {op} {lit})")
    })
}

/// Uniform diagnostic for a statically un-combinable operand pair in an
/// arithmetic lowering ("LHS_TYPE op RHS_TYPE", e.g. `VecStr + Num`).
pub(super) fn arith_mixed_types(lhs: &JsValue, op: &str, rhs: &JsValue) -> TranslateError {
    TranslateError::unsupported(
        "arith_mixed_types",
        format!("{} {} {}", lhs.ty.name(), op, rhs.ty.name()),
    )
}

pub(super) fn translate_binary(
    bin: &BinaryExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    use BinaryOperator::*;

    match bin.operator {
        // N23c: `e instanceof <ErrorClass>` — the tagged-JSON error channel.
        // The throw site collapsed the class instance to a JSON object
        // carrying an `__err_type` tag, and the catch variable is a
        // serde_json::Value, so the check is a tag comparison. Anything
        // else on the right side keeps the pre-existing failure.
        Instanceof => {
            crate::rule_hits::hit("C2");
            let lhs = translate_expr(&bin.left, ctx, scope)?;
            let Expression::Identifier(cls) = &bin.right else {
                return Err(TranslateError::unsupported(
                    "instanceof_rhs",
                    "right side is not a class identifier",
                ));
            };
            if !ctx.error_classes.contains_key(cls.name.as_str()) {
                return Err(TranslateError::unsupported(
                    "instanceof_class",
                    format!("`{}` is not a registered error class", cls.name),
                ));
            }
            Ok(JsValue::new(
                format!(
                    "({}.get(\"__err_type\").and_then(|t| t.as_str()) == Some(\"{}\"))",
                    lhs.code, cls.name
                ),
                JsType::Bool,
            ))
        }
        StrictEquality | StrictInequality => {
            crate::rule_hits::hit("X6");
            if let Some(code) = lib_absent_sentinel_test(bin, ctx) {
                return Ok(JsValue::new(code, JsType::Bool));
            }
            let lhs = translate_expr(&bin.left, ctx, scope)?;
            let rhs = translate_expr(&bin.right, ctx, scope)?;
            // Constant-fold a literal===literal compare: `typeof x` on a
            // statically-typed operand folds to the type-name literal
            // (unary.rs), so `typeof raw !== "string"` on a &str param
            // degenerates to `"string" != "string"` — an eq_op error the
            // generated crate cannot compile under. Fold it here to the
            // JS-truth instead (identical string literals compare equal).
            if let Some(fold) = fold_literal_equality(&lhs, &rhs) {
                let truth = if bin.operator == StrictEquality {
                    fold
                } else {
                    !fold
                };
                return Ok(JsValue::new(truth.to_string(), JsType::Bool));
            }
            // Option vs JS null/undefined: choose the sense here. The
            // strict_eq arms emit a presence test (for `!==`), so `===` must
            // ask for the complement.
            if let Some(code) = lhs.null_compare(&rhs, bin.operator == StrictInequality) {
                return Ok(JsValue::new(code, JsType::Bool));
            }
            let eq = lhs.strict_eq(&rhs);
            if bin.operator == StrictEquality {
                Ok(JsValue::new(eq, JsType::Bool))
            } else {
                Ok(JsValue::new(
                    crate::rust_translator::expr::neg_bare(&eq),
                    JsType::Bool,
                ))
            }
        }
        Equality | Inequality => {
            crate::rule_hits::hit("X6");
            // Loose equality: M1 supports it only for same-type str/num/bool
            if let Some(code) = lib_absent_sentinel_test(bin, ctx) {
                return Ok(JsValue::new(code, JsType::Bool));
            }
            let lhs = translate_expr(&bin.left, ctx, scope)?;
            let rhs = translate_expr(&bin.right, ctx, scope)?;
            // Same literal fold as the strict arm (see there): identical
            // string literals compare equal under loose equality too.
            if let Some(fold) = fold_literal_equality(&lhs, &rhs) {
                let truth = if bin.operator == Equality {
                    fold
                } else {
                    !fold
                };
                return Ok(JsValue::new(truth.to_string(), JsType::Bool));
            }
            // Same sense rule as the strict arm above.
            if let Some(code) = lhs.null_compare(&rhs, bin.operator == Inequality) {
                return Ok(JsValue::new(code, JsType::Bool));
            }
            let eq = lhs.strict_eq(&rhs);
            if bin.operator == Equality {
                Ok(JsValue::new(eq, JsType::Bool))
            } else {
                Ok(JsValue::new(
                    crate::rust_translator::expr::neg_bare(&eq),
                    JsType::Bool,
                ))
            }
        }
        GreaterThan | LessThan | GreaterEqualThan | LessEqualThan => {
            crate::rule_hits::hit("X5");
            bin_comparison(bin, ctx, scope)
        }
        // N23b — bitwise AND/OR/XOR. JS ToInt32s both operands and produces
        // a signed 32-bit int; the corpus shapes are integer masking
        // (`r & 0x3 | 0x8`, routes/46 uuid) and float truncation via
        // `Math.random() * 16 | 0`. A Float operand truncates through the
        // f64→i64 cast (Rust `as` truncates toward zero, matching ToInt32
        // for the corpus's non-negative magnitudes); anything else is
        // rejected rather than guessed.
        BitwiseAnd | BitwiseOR | BitwiseXOR => {
            crate::rule_hits::hit("X9");
            let lhs = translate_expr(&bin.left, ctx, scope)?;
            let rhs = translate_expr(&bin.right, ctx, scope)?;
            let op = match bin.operator {
                BitwiseAnd => "&",
                BitwiseOR => "|",
                _ => "^",
            };
            let to_int = |v: &JsValue| -> Result<String, TranslateError> {
                match v.ty {
                    JsType::Num => Ok(v.code.clone()),
                    JsType::Float => Ok(format!("({}) as i64", v.code)),
                    _ => Err(TranslateError::unsupported(
                        "bitwise_operand",
                        format!(
                            "operand type {} at L{}: {}",
                            v.ty.name(),
                            line_of(ctx.source, bin.span.start),
                            bin.span.source_text(ctx.source).trim()
                        ),
                    )),
                }
            };
            let lhs_i = to_int(&lhs)?;
            let rhs_i = to_int(&rhs)?;
            // clippy identity_op: `x | 0` — the JS ToInt32 idiom on an
            // operand the to_int coercion already made an i64. The `| 0`
            // is the identity there; fold to the (already-coerced) lhs.
            // OR-with-zero only: `& 0` / `^ 0` are real masking ops, and
            // `0 | x` never occurs (the idiom is a trailing guard).
            if bin.operator == BitwiseOR && rhs.ty == JsType::Num && rhs.code.trim() == "0" {
                return Ok(JsValue::new(lhs_i, JsType::Num));
            }
            Ok(JsValue::new(
                format!("({} {} {})", lhs_i, op, rhs_i),
                JsType::Num,
            ))
        }
        Addition | Subtraction | Multiplication | Division | Remainder => {
            crate::rule_hits::hit("X4");
            bin_arithmetic(bin, ctx, scope)
        }
        // P10 (uncovered): every operator a rule above does not name fails
        // the translation — no approximate emission, no fallback match here.
        _ => {
            crate::rule_hits::hit("P10");
            Err(TranslateError::unsupported(
                format!("binary_op_{:?}", bin.operator),
                format!(
                    "L{}: {}",
                    line_of(ctx.source, bin.span.start),
                    bin.span.source_text(ctx.source)
                ),
            ))
        }
    }
}

fn bin_comparison(
    bin: &BinaryExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    use BinaryOperator::*;
    // Numeric comparisons; string operands compare by JS semantics
    // only when both are Str — M1 routes use diff() numbers.
    let mut lhs = translate_expr(&bin.left, ctx, scope)?;
    let mut rhs = translate_expr(&bin.right, ctx, scope)?;
    // `x.len() as i64 < 3` is ambiguous in Rust (`<` parses as a
    // generic open on `i64`) — wrap cast operands in parens.
    lhs.code = parenthesize_cast(&lhs.code);
    rhs.code = parenthesize_cast(&rhs.code);

    // diff(...) chains produce OptStr — coerce to unwrapped string
    // only when comparing to a string literal; numeric comparisons
    // require Num operands.
    let op = match bin.operator {
        GreaterThan => ">",
        LessThan => "<",
        GreaterEqualThan => ">=",
        LessEqualThan => "<=",
        _ => unreachable!(),
    };

    match (&lhs.ty, &rhs.ty) {
        (JsType::Num, JsType::Num) => Ok(JsValue::new(
            format!("({} {} {})", lhs.code, op, rhs.code),
            JsType::Bool,
        )),
        // Float comparisons: f64 <> f64, f64 <> i64 (promote the
        // integer side). JS numbers are doubles — a decimal amount
        // compared against an integer constant must not truncate.
        (JsType::Float, JsType::Float) => Ok(JsValue::new(
            format!("({} {} {})", lhs.code, op, rhs.code),
            JsType::Bool,
        )),
        (JsType::Float, JsType::Num) => Ok(JsValue::new(
            format!("({} {} {})", lhs.code, op, as_f64_paren(&rhs.code)),
            JsType::Bool,
        )),
        (JsType::Num, JsType::Float) => Ok(JsValue::new(
            format!("({} {} {})", as_f64_paren(&lhs.code), op, rhs.code),
            JsType::Bool,
        )),
        (JsType::OptNum, JsType::Num) => Ok(JsValue::new(
            format!("({}.is_some_and(|n| n {} {}))", lhs.code, op, rhs.code),
            JsType::Bool,
        )),
        (JsType::Num, JsType::OptNum) => Ok(JsValue::new(
            format!("({}.is_some_and(|n| {} {} n))", rhs.code, lhs.code, op),
            JsType::Bool,
        )),
        // JSON-value leaf compared with a number: the JSON string
        // leaf is actually numeric at runtime (e.g. a GraphQL count
        // column). Parse it, treating unparseable as false.
        (JsType::OptStr, JsType::Num) => Ok(JsValue::new(
            format!(
                "({}.and_then(|s| s.parse::<i64>().ok()).is_some_and(|v| v {} {}))",
                lhs.opt_str_ref(),
                op,
                rhs.code
            ),
            JsType::Bool,
        )),
        (JsType::Num, JsType::OptStr) => Ok(JsValue::new(
            format!(
                "({}.and_then(|s| s.parse::<i64>().ok()).is_some_and(|v| {} {} v))",
                rhs.opt_str_ref(),
                lhs.code,
                op
            ),
            JsType::Bool,
        )),
        // Str >= Str (lexicographic — JS string comparison semantics).
        // Corpus: `getTimeWithFormat(d, "yyyyMMdd")` results compared.
        (JsType::Str, JsType::Str) => Ok(JsValue::new(
            format!("({} {} {})", lhs.code, op, rhs.code),
            JsType::Bool,
        )),
        // L5b: Option<string> vs Option<string> — lexicographic when
        // both present (177.js checkCount, 4.js saveType); a missing
        // side is falsy (JS null comparisons are false).
        (JsType::OptStr, JsType::OptStr) => Ok(JsValue::new(
            format!(
                "({}.zip({}).is_some_and(|(a, b)| a {} b))",
                lhs.opt_str_ref(),
                rhs.opt_str_ref(),
                op
            ),
            JsType::Bool,
        )),
        // L5b: Option<string> vs string — same zip-with-present
        // policy: a missing side compares false (JS
        // `undefined < "0"` is false, not an ordering). isIDCard's
        // `cs[i] < "0"` (an in-bounds split element) is the corpus
        // form.
        // task101 (create_workbench531): the plain-string side may be an
        // OWNED String local (`currentDate` = date::format(..).to_string()).
        // `str_ref_arg` passes every already-&str-shaped fragment through
        // byte-identically and only borrows the owned shapes — `a > current_date`
        // becomes `a > &current_date` (str: PartialOrd<String>).
        (JsType::OptStr, JsType::Str) => Ok(JsValue::new(
            format!(
                "({}.is_some_and(|a| a {} {}))",
                lhs.opt_str_ref(),
                op,
                rhs.str_ref_arg()
            ),
            JsType::Bool,
        )),
        (JsType::Str, JsType::OptStr) => Ok(JsValue::new(
            format!(
                "({}.is_some_and(|b| {} {} b))",
                rhs.opt_str_ref(),
                lhs.str_ref_arg(),
                op
            ),
            JsType::Bool,
        )),
        // L5b: string vs number — JS ToNumber(str); unparseable → NaN
        // and all comparisons are false (agent_in_province).
        (JsType::Str, JsType::Num | JsType::Float) => Ok(JsValue::new(
            format!(
                "({}.parse::<f64>().ok().is_some_and(|v| v {} {}))",
                lhs.code,
                op,
                as_f64_paren(&rhs.code)
            ),
            JsType::Bool,
        )),
        (JsType::Num | JsType::Float, JsType::Str) => Ok(JsValue::new(
            format!(
                "({}.parse::<f64>().ok().is_some_and(|v| {} {} v))",
                rhs.code,
                as_f64_paren(&lhs.code),
                op
            ),
            JsType::Bool,
        )),
        (JsType::OptStr, JsType::Float) => Ok(JsValue::new(
            format!(
                "({}.and_then(|s| s.parse::<f64>().ok()).is_some_and(|v| v {} {}))",
                lhs.opt_str_ref(),
                op,
                as_f64_paren(&rhs.code)
            ),
            JsType::Bool,
        )),
        (JsType::Float, JsType::OptStr) => Ok(JsValue::new(
            format!(
                "({}.and_then(|s| s.parse::<f64>().ok()).is_some_and(|v| {} {} v))",
                rhs.opt_str_ref(),
                as_f64_paren(&lhs.code),
                op
            ),
            JsType::Bool,
        )),
        // L5b: dynamic JSON leaf vs number — accept both numeric JSON
        // (as_f64) and numeric strings ("3" < 5) (77.js, 192.js,
        // control_address_gps); unparseable → false like JS NaN.
        //
        // `lhs.code` is duplicated (once outside, once inside the
        // `or_else` closure). When the operand is an ASYNC host call
        // (`host.run_fn_dyn(...).await?` — a helper invoked by name)
        // the closure is not `async`, so the duplicate `.await`
        // cannot compile: reject so the whole fn fails the Rust tier
        // instead of mis-compiling.
        // N12: an .await-carrying Json operand can't be duplicated
        // into the closure — evaluate ONCE through bridge `num_cmp` in a
        // single EXPRESSION (N46: an `if` condition cannot host a block;
        // clippy blocks_in_conditions — routes/create_order
        // `sumAgentFee > 0` in an else-if JOIN).
        (JsType::Json, JsType::Num | JsType::Float) if lhs.code.contains(".await") => {
            Ok(JsValue::new(
                format!(
                    "js2rust_bridge::jsrt::misc::num_cmp(&({}), \"{}\", {})",
                    lhs.code,
                    op,
                    num_cmp_f64_operand(&rhs)
                ),
                JsType::Bool,
            ))
        }
        (JsType::Num | JsType::Float, JsType::Json) if rhs.code.contains(".await") => {
            Ok(JsValue::new(
                format!(
                    "js2rust_bridge::jsrt::misc::num_cmp(&({}), \"{}\", {})",
                    rhs.code,
                    flip_op(op),
                    num_cmp_f64_operand(&lhs)
                ),
                JsType::Bool,
            ))
        }
        (JsType::Json, JsType::Num | JsType::Float) if !lhs.code.contains(".await") => {
            Ok(JsValue::new(
                format!(
                    "({}.as_str().and_then(|s| s.parse::<f64>().ok()).or_else(|| {}.as_f64()).is_some_and(|v| v {} {}))",
                    lhs.code,
                    lhs.code,
                    op,
                    as_f64_paren(&rhs.code)
                ),
                JsType::Bool,
            ))
        }
        (JsType::Num | JsType::Float, JsType::Json) if !rhs.code.contains(".await") => {
            Ok(JsValue::new(
                format!(
                    "({}.as_str().and_then(|s| s.parse::<f64>().ok()).or_else(|| {}.as_f64()).is_some_and(|v| {} {} v))",
                    rhs.code,
                    rhs.code,
                    as_f64_paren(&lhs.code),
                    op
                ),
                JsType::Bool,
            ))
        }
        (JsType::Json, JsType::Num | JsType::Float)
        | (JsType::Num | JsType::Float, JsType::Json) => {
            unreachable!("both await-guard arms above cover Json×scalar")
        }
        // N15: dynamic-JSON comparisons — JS `<` compares as STRINGS
        // when both primitives are strings, else numerically
        // (ToNumber; NaN → false). Both operands evaluate ONCE
        // through a single bridge call (N46: an `if` condition cannot
        // host a block; clippy blocks_in_conditions).
        // Json×Str (remind_task L125: `aiRemindCount <
        // maxAiRemindCount`): the Json side may hold a string
        // (lexicographic) or a number (numeric against the parsed
        // Str).
        (JsType::Json, JsType::Str) => Ok(JsValue::new(
            format!(
                "js2rust_bridge::jsrt::misc::json_str_cmp(&({}), \"{}\", {})",
                lhs.code,
                op,
                borrow_str(display_arg(&rhs.code).as_str())
            ),
            JsType::Bool,
        )),
        (JsType::Str, JsType::Json) => Ok(JsValue::new(
            format!(
                "js2rust_bridge::jsrt::misc::json_str_cmp(&({}), \"{}\", {})",
                rhs.code,
                flip_op(op),
                borrow_str(display_arg(&lhs.code).as_str())
            ),
            JsType::Bool,
        )),
        // Json×Json (remind_task deriveTime L857: `currentTime <
        // futureTimeInt`): both strings → lexicographic; otherwise
        // numeric with the usual as_str-parse/as_f64 fallback.
        (JsType::Json, JsType::Json) => Ok(JsValue::new(
            format!(
                "js2rust_bridge::jsrt::misc::json_cmp(&({}), \"{}\", &({}))",
                lhs.code, op, rhs.code
            ),
            JsType::Bool,
        )),
        // N23d: `phoneAccessArr > 0` (routes/119) — JS ToPrimitives
        // the array to its `join(",")` text and compares NUMERICALLY;
        // a parse failure (empty array, non-numeric text) is a NaN
        // comparison, i.e. always false. The corpus shape is a list
        // of unmatched phone numbers, so the join text is numeric
        // whenever the array is non-empty.
        (JsType::JsonVec, JsType::Num | JsType::Float) => Ok(JsValue::new(
            format!(
                "({}.iter().map(|v| v.as_str().map(|s| s.to_string()).unwrap_or_else(|| v.to_string())).collect::<Vec<_>>().join(\",\")).trim().parse::<f64>().ok().is_some_and(|v| v {} {})",
                lhs.code,
                op,
                as_f64_paren(&rhs.code)
            ),
            JsType::Bool,
        )),
        (JsType::Num | JsType::Float, JsType::JsonVec) => Ok(JsValue::new(
            format!(
                "({}.iter().map(|v| v.as_str().map(|s| s.to_string()).unwrap_or_else(|| v.to_string())).collect::<Vec<_>>().join(\",\")).trim().parse::<f64>().ok().is_some_and(|v| {} {} v)",
                rhs.code,
                as_f64_paren(&lhs.code),
                op
            ),
            JsType::Bool,
        )),
        (JsType::VecStr, JsType::Num | JsType::Float) => Ok(JsValue::new(
            format!(
                "({}.join(\",\")).trim().parse::<f64>().ok().is_some_and(|v| v {} {})",
                lhs.code,
                op,
                as_f64_paren(&rhs.code)
            ),
            JsType::Bool,
        )),
        (JsType::Num | JsType::Float, JsType::VecStr) => Ok(JsValue::new(
            format!(
                "({}.join(\",\")).trim().parse::<f64>().ok().is_some_and(|v| {} {} v)",
                rhs.code,
                as_f64_paren(&lhs.code),
                op
            ),
            JsType::Bool,
        )),
        _ => Err(TranslateError::unsupported(
            "comparison_mixed_types",
            format!(
                "{} {} {} at L{}: {}",
                lhs.ty.name(),
                op,
                rhs.ty.name(),
                line_of(ctx.source, bin.span.start),
                bin.span.source_text(ctx.source).trim()
            ),
        )),
    }
}

/// B5c pass 2: build the concat format!, merging an operand that is
/// itself a format! emission (a nested string concat — clippy
/// format_in_format_args on the output). A shape the scanner rejects
/// keeps today's nested emission verbatim.
fn concat2(l: &str, r: &str) -> String {
    concat_format(&[l, r]).unwrap_or_else(|| format!("format!(\"{{}}{{}}\", {}, {})", l, r))
}

/// N46: `frag` as a bare f64 expression for bridge `num_cmp` (which takes
/// `f64` directly — an i64 literal becomes `N_f64`, no cast parens).
/// N46: a Str-operand expression as a `&str` borrow for bridge
/// `json_str_cmp` — an owned String local passes `&x[..]`-free `.as_str()`,
/// a literal is already `&str`, a chain read (`Option<&str>` ref-frame)
/// derefs through `.as_deref().unwrap_or("")`.
fn borrow_str(frag: &str) -> std::borrow::Cow<'_, str> {
    let f = frag.trim();
    if f.starts_with('&') {
        return std::borrow::Cow::Borrowed(f);
    }
    if f.starts_with('"') {
        return std::borrow::Cow::Borrowed(f);
    }
    if f.contains(".as_deref()") || f.contains(".as_str()") {
        return std::borrow::Cow::Owned(format!(
            "{}.unwrap_or(\"\")",
            f.trim_end_matches(".as_deref()")
        ));
    }
    std::borrow::Cow::Owned(format!("{}.as_str()", f))
}

fn as_f64_paren_num(frag: &str) -> String {
    if let Some(base) = strip_i64_suffix(frag) {
        return format!("{base}_f64");
    }
    if is_num_literal(frag) {
        format!("{}_f64", frag.trim())
    } else {
        // N48b: a self-parenthesized fragment (binary arithmetic emission)
        // binds the cast to the whole expression WITHOUT the extra
        // wrapper — the old `({} as f64)` wrapper was needless
        // parentheses at the bare argument slot of the bridge call.
        let f = frag.trim();
        if f.starts_with('(') && f.ends_with(')') {
            format!("{} as f64", f)
        } else {
            format!("({} as f64)", f)
        }
    }
}

/// N48c: the f64 operand of the bridge `num_cmp` — an operand already
/// typed Float is f64 (no cast; `remain as f64` was casting to the same
/// type, create_workbench531), a Num one goes through the cast helper.
fn num_cmp_f64_operand(v: &JsValue) -> String {
    match v.ty {
        JsType::Float => v.code.trim().to_string(),
        _ => as_f64_paren_num(&v.code),
    }
}

/// N46: mirror the comparison when the operands are swapped into `num_cmp`
/// (the bridge always takes the JSON operand first).
fn flip_op(op: &str) -> &'static str {
    match op {
        ">" => "<",
        ">=" => "<=",
        "<" => ">",
        "<=" => ">=",
        "==" => "==",
        "!=" => "!=",
        _ => ">",
    }
}

fn bin_arithmetic(
    bin: &BinaryExpression<'_>,
    ctx: &RouteCtx,
    scope: &Scope,
) -> Result<JsValue, TranslateError> {
    use BinaryOperator::*;
    let lhs = translate_expr(&bin.left, ctx, scope)?;
    let rhs = translate_expr(&bin.right, ctx, scope)?;
    let op = numeric_binop(bin.operator).unwrap();
    match (&lhs.ty, &rhs.ty) {
        // M2: `+` on strings is concatenation (JS coercion).
        // Any operand may be OptStr (null/undefined -> "").
        (JsType::Str, JsType::Str) if bin.operator == Addition => Ok(JsValue::new(
            concat2(&display_arg(&lhs.code), &display_arg(&rhs.code)),
            JsType::Str,
        )),
        (JsType::OptStr, _) if bin.operator == Addition => {
            let l = lhs.coerce_str().unwrap();
            let r = rhs
                .coerce_str()
                .ok_or_else(|| arith_mixed_types(&lhs, op, &rhs))?;
            Ok(JsValue::new(
                concat2(&display_arg(&l), &display_arg(&r)),
                JsType::Str,
            ))
        }
        (_, JsType::OptStr) if bin.operator == Addition => {
            let l = lhs
                .coerce_str()
                .ok_or_else(|| arith_mixed_types(&lhs, op, &rhs))?;
            let r = rhs.coerce_str().unwrap();
            Ok(JsValue::new(
                concat2(&display_arg(&l), &display_arg(&r)),
                JsType::Str,
            ))
        }
        (JsType::Str, _) | (_, JsType::Str) if bin.operator == Addition => {
            // Str + Num / Num + Str: JS coerces both to string.
            let l = lhs
                .coerce_str()
                .ok_or_else(|| arith_mixed_types(&lhs, op, &rhs))?;
            let r = rhs
                .coerce_str()
                .ok_or_else(|| arith_mixed_types(&lhs, op, &rhs))?;
            Ok(JsValue::new(
                concat2(&display_arg(&l), &display_arg(&r)),
                JsType::Str,
            ))
        }
        (JsType::Num, JsType::Num) => {
            // clippy identity_op: `1 * x` / `x * 1` — the literal-1
            // multiplier is a JS unit annotation (1*60*60*1000); the
            // emitted `1 * x` is an identity op. Fold to the other
            // operand — bare is safe in every slot (a nested expression
            // carries its own paren layer from its own emission).
            if op == "*" {
                if lhs.code.trim() == "1" {
                    return Ok(JsValue::new(rhs.code.clone(), JsType::Num));
                }
                if rhs.code.trim() == "1" {
                    return Ok(JsValue::new(lhs.code.clone(), JsType::Num));
                }
            }
            // JS `/` is real division — a fraction must survive
            // (4.js x = out_province / all_province). Division
            // promotes to f64; other ops stay integer unless a
            // float-producing call is involved.
            if op == "/" {
                return Ok(JsValue::new(
                    // One outer layer (operand safety); the `as` casts bind
                    // tighter than `/` so they go BARE — clippy
                    // needless_parens on the generated output. A bare numeric
                    // literal casts via the typed-literal form instead
                    // (unnecessary_cast).
                    format!("({} / {})", as_f64(&lhs.code), as_f64(&rhs.code)),
                    JsType::Float,
                ));
            }
            // If either operand involves a float-producing call
            // (e.g. host.random_f64()), promote both to f64 and
            // cast the result back to i64. This preserves the JS
            // semantics of `Math.random() * HOUR_MS` producing
            // a fractional value that newDelay later rounds.
            let l = &lhs.code;
            let r = &rhs.code;
            if l.contains("random_f64")
                || r.contains("random_f64")
                || l.contains(" as f64")
                || r.contains(" as f64")
                || l.contains("parse::<f64>")
                || r.contains("parse::<f64>")
            {
                Ok(JsValue::new(
                    format!("({} {} {}) as i64", as_f64(l), op, as_f64(r)),
                    JsType::Num,
                ))
            } else {
                Ok(JsValue::new(format!("({} {} {})", l, op, r), JsType::Num))
            }
        }
        // Float arithmetic: any Float operand promotes the whole
        // expression to f64 (JS numbers are doubles). Result stays
        // Float so fraction survives through toString / further ops.
        (JsType::Float, JsType::Float) => Ok(JsValue::new(
            format!("({} {} {})", lhs.code, op, rhs.code),
            JsType::Float,
        )),
        (JsType::Float, JsType::Num) => Ok(JsValue::new(
            format!("({} {} {})", lhs.code, op, as_f64(&rhs.code)),
            JsType::Float,
        )),
        (JsType::Num, JsType::Float) => Ok(JsValue::new(
            format!("({} {} {})", as_f64(&lhs.code), op, rhs.code),
            JsType::Float,
        )),
        // Optional-numeral operand. JS `opt / n` where opt is undefined
        // yields NaN; the corpus guards those sites with a truthiness
        // test, so `map_or(0, ..)` is the accepted empty-value stand-in.
        // Division is real division in JS (Batch4 #1: routes/11
        // `order.agent_pay?.pay_amount / 100` — a 150-fen payment is
        // 1.5 yuan, not 1), so the `/` arms go through f64 like the
        // Num/Num arm above; every other operator stays integer.
        (JsType::OptNum, JsType::Num) => {
            if bin.operator == Division {
                return Ok(JsValue::new(
                    format!(
                        "({}.map_or(0.0, |n| {} / {}))",
                        lhs.code,
                        as_f64("n"),
                        as_f64(&rhs.code)
                    ),
                    JsType::Float,
                ));
            }
            Ok(JsValue::new(
                format!("({}.map_or(0, |n| n {} {}))", lhs.code, op, rhs.code),
                JsType::Num,
            ))
        }
        (JsType::Num, JsType::OptNum) => {
            if bin.operator == Division {
                return Ok(JsValue::new(
                    format!(
                        "({}.map_or(0.0, |n| {} / {}))",
                        rhs.code,
                        as_f64(&lhs.code),
                        as_f64("n")
                    ),
                    JsType::Float,
                ));
            }
            Ok(JsValue::new(
                format!("({}.map_or(0, |n| {} {} n))", rhs.code, lhs.code, op),
                JsType::Num,
            ))
        }
        // N22: JS `+` where NEITHER side is statically a string but
        // at least one is a JSON leaf (a local-helper call result —
        // `getToDayMinute(..)` types Json). The old default
        // stringified both sides (`currentDiff = string` →
        // assign_num_from_str, remind_task deriveTime
        // `(1440 - currentTime) + futureTimeInt`), but JS `+` is
        // NUMERIC unless a string value participates, and a JSON
        // leaf holding a string at a numeric-add site would fail its
        // downstream Num uses anyway. ToNumber both sides
        // (coerce_to_i64: as_i64 unwrap_or 0 for JSON — the same
        // NaN->0 approximation the comparison arms use).
        (JsType::Num | JsType::Float, JsType::Json)
        | (JsType::Json, JsType::Num | JsType::Float)
        | (JsType::Json, JsType::Json)
            if bin.operator == Addition =>
        {
            let l = coerce_to_i64(&lhs).ok_or_else(|| arith_mixed_types(&lhs, op, &rhs))?;
            let r = coerce_to_i64(&rhs).ok_or_else(|| arith_mixed_types(&lhs, op, &rhs))?;
            Ok(JsValue::new(format!("({} {} {})", l, op, r), JsType::Num))
        }
        // A string operand against a FLOAT in `- * / %` context: JS
        // ToNumber with f64 precision — parseFloat semantics,
        // unparseable -> NaN (which then propagates like JS).
        // getDistance's split-element coords (`lat1 * Math.PI`) are
        // the corpus form; empties are guarded by
        // `if (!lng1) return null` before the math.
        //
        // String vs INTEGER deliberately falls through to the
        // `coerce_to_i64` fallback below (`days * DAY_MS` in
        // routes/17 must stay Num — a Float there breaks
        // `new Date(ms + days*DAY_MS)`).
        (JsType::Str | JsType::OptStr | JsType::Json, JsType::Float)
        | (JsType::Float, JsType::Str | JsType::OptStr | JsType::Json)
            if matches!(
                bin.operator,
                Subtraction | Multiplication | Division | Remainder
            ) =>
        {
            let l = numeric_operand_f64(&lhs)?;
            let r = numeric_operand_f64(&rhs)?;
            Ok(JsValue::new(format!("({} {} {})", l, op, r), JsType::Float))
        }
        _ => {
            // L3 loose typing: JS arithmetic coerces operands at
            // runtime. `+` stringifies (string concat dominates the
            // corpus: `"" + resp.field`); `- * /` ToNumber-coerces
            // (string/JSON leaves parse; unparseable -> 0).
            if bin.operator == Addition {
                let l = lhs
                    .coerce_str()
                    .ok_or_else(|| arith_mixed_types(&lhs, op, &rhs))?;
                let r = rhs
                    .coerce_str()
                    .ok_or_else(|| arith_mixed_types(&lhs, op, &rhs))?;
                Ok(JsValue::new(
                    concat2(&display_arg(&l), &display_arg(&r)),
                    JsType::Str,
                ))
            } else {
                let l = coerce_to_i64(&lhs).ok_or_else(|| arith_mixed_types(&lhs, op, &rhs))?;
                let r = coerce_to_i64(&rhs).ok_or_else(|| arith_mixed_types(&lhs, op, &rhs))?;
                Ok(JsValue::new(format!("({} {} {})", l, op, r), JsType::Num))
            }
        }
    }
}

/// One operand of a `- * / %` whose other side is a (possibly optional)
/// string, rendered as an `f64` expression: Num casts up, Float passes
/// through, a string side is already lowered by the caller.
pub(super) fn numeric_operand_f64(v: &JsValue) -> Result<String, TranslateError> {
    match &v.ty {
        JsType::Num => Ok(as_f64_paren(&v.code)),
        JsType::Float => Ok(v.code.clone()),
        JsType::OptStr => Ok(format!(
            "({}.and_then(|s| s.parse::<f64>().ok()).unwrap_or(f64::NAN))",
            v.opt_str_ref()
        )),
        JsType::Str => Ok(format!("({}.parse::<f64>().unwrap_or(f64::NAN))", v.code)),
        // A JSON leaf read back as a number (`a * times` where `a` is a
        // graphql/JSON leaf). Non-numeric JSON behaves like JS NaN.
        JsType::Json | JsType::Any => Ok(format!("({}.as_f64().unwrap_or(f64::NAN))", v.code)),
        other => Err(TranslateError::unsupported(
            "arith_mixed_types",
            format!("string coercion with {}", other.name()),
        )),
    }
}
/// Wrap an expression containing an `as` cast in parens so a following
/// comparison operator is not parsed as generic arguments
/// (`x.len() as i64 < 3` -> `(x.len() as i64) < 3`).
pub(super) fn parenthesize_cast(code: &str) -> String {
    let t = code.trim();
    if t.contains(" as ") && !(t.starts_with('(') && t.ends_with(')')) {
        format!("({})", t)
    } else {
        t.to_string()
    }
}

/// L3 loose typing: JS ToNumber coercion for `- * /` operands. String and
/// JSON leaves parse at runtime (unparseable/missing -> 0, matching JS
/// `NaN -> 0` approximation used across this translator).
pub(crate) fn coerce_to_i64(v: &JsValue) -> Option<String> {
    match v.ty {
        JsType::Num => Some(v.code.clone()),
        JsType::OptNum => Some(format!("{}.unwrap_or(0)", v.code)),
        // A JS number that came through a float-producing path (`Number(x)`,
        // `parseFloat`, `/`) landing in an i64 slot — Batch4 #2: routes/95
        // `newDelay(operatorTimeAt + Number(intervalDays) * DAY_MS - today)`.
        // The delay is milliseconds and the ctor rounds at the ms→s
        // boundary, so truncating a sub-millisecond fraction is a no-op;
        // an integral f64 casts exactly.
        JsType::Float => Some(format!("({}) as i64", v.code)),
        JsType::Str => Some(format!("({}).parse::<i64>().unwrap_or(0)", v.code)),
        // A JSON-sourced chain leaf (`res.delay` off a host JSON result)
        // carries the kept `Value` in `json_leaf_truthy`; its string view is
        // None because the JSON value is a number, so parsing the string
        // would yield 0 — read the number out of the kept Value instead.
        JsType::OptStr => Some(match &v.json_leaf_truthy {
            Some(keep) => format!("{}.as_i64().unwrap_or(0)", keep),
            None => format!(
                "{}.and_then(|s| s.parse::<i64>().ok()).unwrap_or(0)",
                v.opt_str_ref()
            ),
        }),
        JsType::Json => Some(format!("{}.as_i64().unwrap_or(0)", v.code)),
        JsType::Bool => Some(format!("(({}) as i64)", v.code)),
        _ => None,
    }
}
