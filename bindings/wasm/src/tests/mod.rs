use goatd::TreeDecomposition;

use super::*;

const CHORDED_CYCLE: &str = "p tw 4 5\n1 2\n2 3\n3 4\n4 1\n1 3\n";

fn take_c_string(ptr: *mut c_char) -> String {
    assert!(!ptr.is_null());
    let text = unsafe { CStr::from_ptr(ptr.cast_const()) }
        .to_str()
        .expect("returned C string is UTF-8")
        .to_owned();
    unsafe { goatd_string_free(ptr) };
    text
}

#[test]
fn run_decomposes_with_all_five_orders() {
    let graph = Graph::from_gr(CHORDED_CYCLE).expect("chorded cycle parses");
    let cases = [
        (ORDER_MIN_FILL, 0, 0),
        (ORDER_MIN_DEGREE, 0, 0),
        (ORDER_NESTED_DISSECTION, 0, 0),
        (ORDER_FLOWCUTTER, 0, 200),
        (ORDER_PORTFOLIO, 0, 200),
    ];
    for (order, seed, budget_ms) in cases {
        let td_text = run(CHORDED_CYCLE, order, seed, budget_ms)
            .unwrap_or_else(|err| panic!("order {order} failed: {err}"));
        let td = TreeDecomposition::from_td(&td_text).expect("output is valid PACE .td");
        td.validate(&graph).expect("output decomposes the input");
        assert_eq!(td.treewidth(), 2, "order {order}");
    }
}

#[test]
fn run_handles_empty_graph() {
    let td_text = run("p tw 0 0\n", ORDER_MIN_FILL, 0, 0).expect("empty graph decomposes");
    assert!(td_text.starts_with("s td "), "{td_text}");
}

#[test]
fn run_rejects_seed_for_flowcutter_unknown_order_and_bad_gr() {
    let seed_err = run(CHORDED_CYCLE, ORDER_FLOWCUTTER, 7, 200)
        .expect_err("FlowCutter does not accept a non-zero seed");
    assert!(seed_err.contains("seed"), "{seed_err}");
    assert!(seed_err.contains("flowcutter"), "{seed_err}");

    let order_err = run(CHORDED_CYCLE, 99, 0, 0).expect_err("order 99 is unknown");
    assert!(order_err.contains("99"), "{order_err}");

    let gr_err = run("not a graph\n", ORDER_MIN_FILL, 0, 0).expect_err("invalid .gr fails");
    assert!(!gr_err.is_empty());
}

#[test]
fn into_c_string_formats_ok_error_and_interior_nul() {
    assert_eq!(
        take_c_string(into_c_string(Ok("s td 0 0 0\n".to_owned()))),
        "s td 0 0 0\n"
    );
    assert_eq!(
        take_c_string(into_c_string(Err("bad input".to_owned()))),
        "error: bad input"
    );
    assert_eq!(
        take_c_string(into_c_string(Ok("a\0b".to_owned()))),
        "error: the result contains a NUL byte"
    );
    unsafe { goatd_string_free(std::ptr::null_mut()) };
}

#[test]
fn goatd_decompose_handles_null_invalid_utf8_and_valid_input() {
    let null_msg =
        take_c_string(unsafe { goatd_decompose(std::ptr::null(), ORDER_MIN_FILL, 0, 0) });
    assert_eq!(null_msg, "error: no graph");

    let bad_utf8: [u8; 2] = [0xff, 0];
    let utf8_msg = take_c_string(unsafe {
        goatd_decompose(bad_utf8.as_ptr().cast::<c_char>(), ORDER_MIN_FILL, 0, 0)
    });
    assert_eq!(utf8_msg, "error: the graph is not UTF-8");

    let input = CString::new(CHORDED_CYCLE).expect("no interior NUL");
    let td_text = take_c_string(unsafe { goatd_decompose(input.as_ptr(), ORDER_MIN_FILL, 0, 0) });
    assert!(td_text.starts_with("s td "), "{td_text}");
}
