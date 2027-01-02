use goatd::{Graph, TreeDecomposition};

use crate::{goatd, grid_gr, scratch, stderr_of};

#[test]
fn every_order_writes_a_valid_decomposition_of_the_grid() {
    let dir = scratch("every_order");
    let gr = dir.join("grid.gr");
    std::fs::write(&gr, grid_gr()).expect("write the graph");
    let graph = Graph::from_gr(&grid_gr()).expect("the grid parses");

    let orders: &[&[&str]] = &[
        &["--order", "minfill"],
        &["--order", "minfill", "--ties", "sample", "--seed", "7"],
        &["--order", "mindegree"],
        &["--order", "mindegree", "--ties", "sample"],
        &["--order", "nested-dissection"],
        &["--order", "flowcutter"],
        &["--order", "flowcutter", "--budget", "200"],
        &["--order", "flowcutter", "--steps", "2000"],
        &["--order", "merge-loop"],
        &["--order", "merge-loop", "--budget", "200", "--seed", "7"],
        &[
            "--order",
            "portfolio",
            "--budget",
            "500",
            "--hard-budget",
            "750",
        ],
        &["--order", "minfill", "--refine"],
        // Without a budget the portfolio runs no FlowCutter candidate of its
        // own, so a refinement pass after it has work to do.
        &["--order", "portfolio", "--refine"],
    ];
    for (i, order) in orders.iter().enumerate() {
        let td_path = dir.join(format!("{i}.td"));
        let mut args: Vec<&str> = vec![gr.to_str().unwrap(), "--out", td_path.to_str().unwrap()];
        args.extend_from_slice(order);
        let out = goatd(&args, None);
        assert!(
            out.status.success(),
            "{order:?} failed: {}",
            stderr_of(&out)
        );
        assert!(
            out.stdout.is_empty(),
            "{order:?} wrote to stdout although --out was given"
        );
        let text = std::fs::read_to_string(&td_path).expect("the .td was written");
        let td = TreeDecomposition::from_td(&text).expect("goatd wrote a well-formed .td");
        td.validate(&graph)
            .unwrap_or_else(|error| panic!("{order:?}: {error}"));
        assert!(
            td.treewidth() <= 4,
            "{order:?}: width {} on a treewidth-3 grid",
            td.treewidth()
        );
    }
}

#[test]
fn stdin_in_and_stdout_out_by_default() {
    let out = goatd(&["-"], Some(&grid_gr()));
    assert!(out.status.success(), "{}", stderr_of(&out));
    let text = String::from_utf8(out.stdout).expect("utf-8");
    assert!(text.starts_with("s td "), "not a .td: {text}");
    let td = TreeDecomposition::from_td(&text).expect("a well-formed .td on stdout");
    td.validate(&Graph::from_gr(&grid_gr()).unwrap())
        .expect("the decomposition written to stdout is valid");
}

#[test]
fn disconnected_and_empty_graphs_are_written_as_one_pace_bag_tree() {
    for graph in [Graph::new(4, [(0, 1), (2, 3)]), Graph::new(0, [])] {
        let out = goatd(&["-"], Some(&graph.to_gr()));
        assert!(out.status.success(), "{}", stderr_of(&out));
        let text = String::from_utf8(out.stdout).expect("utf-8");
        let td = TreeDecomposition::from_td(&text).expect("one PACE bag tree");
        td.validate(&graph)
            .expect("the serialized decomposition remains valid");
    }
}

#[test]
fn a_seeded_sampling_run_repeats_itself() {
    let run = |seed: &str| {
        let args = [
            "-", "--order", "minfill", "--ties", "sample", "--seed", seed,
        ];
        let out = goatd(&args, Some(&grid_gr()));
        assert!(out.status.success(), "{}", stderr_of(&out));
        out.stdout
    };
    assert_eq!(run("11"), run("11"));
}

#[test]
fn a_weights_file_biases_the_sample_and_is_checked_against_the_graph() {
    let dir = scratch("weights");
    let weights = dir.join("w.txt");
    std::fs::write(&weights, "1\n2\n3\n4\n5\n6\n7\n8\n9\n").expect("write weights");
    let out = goatd(
        &[
            "-",
            "--order",
            "minfill",
            "--ties",
            "sample",
            "--weights",
            weights.to_str().unwrap(),
        ],
        Some(&grid_gr()),
    );
    assert!(out.status.success(), "{}", stderr_of(&out));

    std::fs::write(&weights, "1\n2\n").expect("write too few weights");
    let out = goatd(
        &[
            "-",
            "--order",
            "minfill",
            "--ties",
            "sample",
            "--weights",
            weights.to_str().unwrap(),
        ],
        Some(&grid_gr()),
    );
    assert_eq!(out.status.code(), Some(1));
    let err = stderr_of(&out);
    assert!(
        err.contains("2 weights") && err.contains("9 vertices"),
        "the error must give both counts: {err}"
    );
}

#[test]
fn weights_file_accepts_comments_and_rejects_bad_integers_or_missing_files() {
    let dir = scratch("weights_edge");
    let weights = dir.join("w.txt");
    std::fs::write(
        &weights,
        "c header comment\n\n1\n2\nc mid\n3\n4\n5\n6\n7\n8\n9\n",
    )
    .expect("write weights with comments");
    let out = goatd(
        &[
            "-",
            "--order",
            "minfill",
            "--ties",
            "sample",
            "--weights",
            weights.to_str().unwrap(),
        ],
        Some(&grid_gr()),
    );
    assert!(out.status.success(), "{}", stderr_of(&out));

    std::fs::write(&weights, "1\n2\nnot_an_int\n4\n5\n6\n7\n8\n9\n").expect("write bad weights");
    let bad = goatd(
        &[
            "-",
            "--order",
            "minfill",
            "--ties",
            "sample",
            "--weights",
            weights.to_str().unwrap(),
        ],
        Some(&grid_gr()),
    );
    assert_eq!(bad.status.code(), Some(1));
    let err = stderr_of(&bad);
    assert!(
        err.contains("not_an_int") && err.contains("not a vertex weight"),
        "{err}"
    );

    let missing = dir.join("does_not_exist.txt");
    let miss = goatd(
        &[
            "-",
            "--order",
            "minfill",
            "--ties",
            "sample",
            "--weights",
            missing.to_str().unwrap(),
        ],
        Some(&grid_gr()),
    );
    assert_eq!(miss.status.code(), Some(1));
    assert!(stderr_of(&miss).contains("does_not_exist.txt"));
}

#[test]
fn unwritable_out_path_exits_one_naming_the_path() {
    let dir = scratch("unwritable_out");
    let bad_out = dir.join("missing_parent_dir").join("out.td");
    let out = goatd(
        &[
            "-",
            "--order",
            "minfill",
            "--out",
            bad_out.to_str().unwrap(),
        ],
        Some(&grid_gr()),
    );
    assert_eq!(out.status.code(), Some(1));
    let err = stderr_of(&out);
    assert!(
        err.contains("cannot write") && err.contains("out.td"),
        "{err}"
    );
}

#[test]
fn a_bad_graph_is_an_error_naming_the_input() {
    let out = goatd(&["-"], Some("p tw 2 1\n1 3\n"));
    assert_eq!(out.status.code(), Some(1));
    let err = stderr_of(&out);
    assert!(err.contains("vertex 3"), "{err}");

    let out = goatd(&["/nonexistent/graph.gr"], None);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr_of(&out).contains("/nonexistent/graph.gr"));
}

#[test]
fn help_prints_the_usage_and_exits_zero() {
    for flag in ["--help", "-h"] {
        let out = goatd(&[flag], None);
        assert!(out.status.success(), "{flag} failed: {}", stderr_of(&out));
        let help = String::from_utf8_lossy(&out.stdout);
        assert!(help.starts_with("usage: goatd"), "{flag}: {help}");
        assert!(help.contains("portfolio"), "{flag}: {help}");
    }
}
