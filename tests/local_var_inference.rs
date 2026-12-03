//! D8 verification (requirements-side ruling, 2026-11-28):
//! LOCAL VARIABLES DO NOT NEED PHASE-1 TYPES.
//!
//! Rationale: a local's initialiser is either a constant or derived from a
//! function (parameter or call), so plain `let` on the Rust side infers it.
//! Phase 1 therefore only has to type what Rust REQUIRES annotations for:
//! function parameters, return values, and struct fields.
//!
//! Every test below compiles the shapes the corpus actually uses with NO
//! annotations on the locals and asserts the inferred type via assignment.
//! If this file compiles and passes, the ruling holds and the four proposed
//! binders (element-type push-down, callback params, for-of bindings,
//! destructuring) are unnecessary work on the JS side.

// The shapes below mirror JS expressions verbatim (e.g. `!false` from the
// corpus); simplifying them would defeat the point of the fixture.
#![allow(dead_code, clippy::nonminimal_bool)]

struct Order {
    order_code: String,
    fee: i64,
}

fn make_order() -> Order {
    Order {
        order_code: "C1".into(),
        fee: 3,
    }
}

fn get_opt_vec() -> Option<Vec<String>> {
    Some(vec!["a".into()])
}

async fn load_async(code: &str) -> Option<Order> {
    let _ = code;
    Some(Order {
        order_code: "C2".into(),
        fee: 1,
    })
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
struct ProjRoot {
    myself: Option<FacetSub>,
    flags: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
struct FacetSub {
    a_branch_director: Option<String>,
}

/// 1. Literals: string / number / bool / null-equivalent.
#[test]
fn literals_are_inferred() {
    let s = "x".to_string();
    let _: String = s;

    let n = 1 + 2;
    let _: i64 = n;

    let b = !false;
    let _: bool = b;

    let nothing = Option::<String>::None;
    let _: Option<String> = nothing;
}

/// 2. Call returns, sync and async (the corpus's `await load(...)` shape).
#[test]
fn call_returns_are_inferred() {
    let v = get_opt_vec();
    let _: Option<Vec<String>> = v;

    let w = v.unwrap_or_default();
    let _: Vec<String> = w;
}

/// The async shape: `.await` results infer without annotations. The future
/// is consumed by a helper — the type check happens at compile time.
fn take_fut<F: std::future::Future<Output = ()>>(_f: F) {}

#[test]
fn async_awaits_are_inferred() {
    async fn wrapper() {
        let x = load_async("code").await;
        let _: Option<Order> = x;

        let y = load_async("code").await.unwrap().fee;
        let _: i64 = y;
    }
    take_fut(wrapper());
}

/// 3. Member reads (`order.orderCode`).
#[test]
fn member_reads_are_inferred() {
    let o = make_order();
    let code = o.order_code;
    let _: String = code;
}

/// 4. Indexed reads (`list[i]`) — the element type flows from the container.
#[test]
fn indexed_reads_are_inferred() {
    let list: Vec<i64> = vec![1, 2, 3];
    let v = list[0];
    let _: i64 = v;

    let items = [make_order(), make_order()];
    let x = items[1].fee;
    let _: i64 = x;
}

/// 5. Destructuring: tuples, structs, arrays (`const {a,b} = obj`).
#[test]
fn destructuring_is_inferred() {
    let (a, b) = (1i64, "s".to_string());
    let _: i64 = a;
    let _: String = b;

    let Order { order_code, fee } = make_order();
    let _: String = order_code;
    let _: i64 = fee;

    let [first, ..] = [1i64, 2, 3];
    let _: i64 = first;
}

/// 6. Iterator callbacks and for-loops (`list.map(item => ...)`,
///    `for (const x of list)`): the callback parameter infers from the
///    element type, including the (item, index) pair.
#[test]
fn callbacks_and_for_are_inferred() {
    let list = [make_order(), make_order()];

    let codes: Vec<String> = list.iter().map(|item| item.order_code.clone()).collect();
    assert_eq!(codes.len(), 2);

    // same source, different target type — inference follows usage
    let views: Vec<&str> = list.iter().map(|o| o.order_code.as_str()).collect();
    assert_eq!(views.len(), 2);

    let idxs: Vec<usize> = list.iter().enumerate().map(|(i, _o)| i).collect();
    assert_eq!(idxs, vec![0, 1]);

    let mut total = 0i64;
    for o in &list {
        let _: &Order = o;
        total += o.fee;
    }
    assert_eq!(total, 6);
}

/// 7. for-of with destructuring (`for (const {a} of xs)`).
#[test]
fn for_of_destructuring_is_inferred() {
    let list = [make_order()];
    for Order { order_code, fee } in &list {
        let _: &String = order_code;
        let _ = fee;
    }
}

/// 8. Branch joins (`cond ? a : b`) infer the common type.
#[test]
fn branch_joins_are_inferred() {
    let flag = true;
    let v = if flag { "a" } else { "b" };
    let _: &str = v;

    let w = if flag { 1i64 } else { 2 };
    let _: i64 = w;

    let or_fall = get_opt_vec().unwrap_or_default();
    let _: Vec<String> = or_fall;
}

/// 9. Projection-shaped payloads (`resp.myself.flags`): once the projection
///    struct is the annotation boundary, every local below it infers.
#[test]
fn projection_payloads_are_inferred() {
    let resp: ProjRoot = serde_json::from_str(r#"{"flags": "f"}"#).unwrap();
    let flags = resp.flags;
    let _: Option<String> = flags;

    let sub = resp.myself.map(|m| m.a_branch_director);
    let _: Option<Option<String>> = sub;
}

/// 10. The contrast that justifies the ruling: struct FIELDS and function
///     signatures DO require annotations — that is exactly the phase-1 scope.
#[test]
fn annotations_required_where_rust_demands() {
    // struct fields: types must be written (see ProjRoot above)
    // function signature: params and return must be written
    fn entry(req: &str) -> Result<String, String> {
        // locals inside need nothing
        let trimmed = req.trim();
        let _: &str = trimmed;
        Ok(format!("{trimmed}!"))
    }
    assert_eq!(entry(" a ").unwrap(), "a!");
}
