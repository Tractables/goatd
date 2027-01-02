use goatd::{Graph, TreeDecomposition};

use crate::{goatd, grid_gr, stderr_of};

fn assert_refused_with(flags: &[&str], expected: &[&str]) {
    let mut args: Vec<&str> = if flags.is_empty() { vec![] } else { vec!["-"] };
    args.extend_from_slice(flags);
    let out = goatd(&args, Some(&grid_gr()));
    assert_eq!(
        out.status.code(),
        Some(2),
        "{flags:?} must be a usage error; stderr: {}",
        stderr_of(&out)
    );
    let err = stderr_of(&out);
    for want in expected {
        assert!(
            err.contains(want),
            "{flags:?}: must name {want:?}, got: {err}"
        );
    }
}

/// An order-specific flag is refused under another order, and the message
/// names the flag and both orders.
#[test]
fn an_unsupported_flag_is_refused_naming_the_flag_and_the_order() {
    let cases: &[(&[&str], &[&str])] = &[
        (
            &["--order", "minfill", "--steps", "10"],
            &["--steps", "minfill", "flowcutter"],
        ),
        (
            &["--order", "flowcutter", "--seed", "3"],
            &["--seed", "flowcutter"],
        ),
        (
            &["--order", "nested-dissection", "--ties", "sample"],
            &["--ties sample", "nested-dissection", "minfill or mindegree"],
        ),
        (
            &["--order", "portfolio", "--ties", "sample"],
            &["--ties sample", "portfolio"],
        ),
        (
            &["--order", "flowcutter", "--weights", "w.txt"],
            &["--weights", "flowcutter", "minfill or mindegree"],
        ),
        (
            &["--order", "portfolio", "--budget", "100", "--refine"],
            &["--refine", "portfolio", "--budget"],
        ),
        (
            &["--order", "flowcutter", "--no-sampling-patience"],
            &["--no-sampling-patience", "flowcutter", "portfolio"],
        ),
        (
            &["--order", "flowcutter", "--expensive-orders-up-to", "50000"],
            &["--expensive-orders-up-to", "flowcutter", "portfolio"],
        ),
        (
            &["--order", "flowcutter", "--trace"],
            &["--trace", "flowcutter", "portfolio"],
        ),
    ];
    for &(flags, expected) in cases {
        assert_refused_with(flags, expected);
    }
    assert_portfolio_only_flags_refused_under_minfill();
}

fn assert_portfolio_only_flags_refused_under_minfill() {
    let cases: &[(&[&str], &[&str])] = &[
        (&["--hard-budget", "10"], &["--hard-budget", "minfill"]),
        (&["--no-hedge"], &["--no-hedge", "minfill"]),
        (
            &["--no-bipartite-lift"],
            &["--no-bipartite-lift", "minfill"],
        ),
        (
            &["--bipartite-lift-rate", "150"],
            &["--bipartite-lift-rate", "minfill"],
        ),
        (&["--mcs-up-to", "500"], &["--mcs-up-to"]),
        (&["--no-mcs"], &["--no-mcs", "minfill"]),
        (&["--mcsm-up-to", "500"], &["--mcsm-up-to"]),
        (&["--no-mcsm"], &["--no-mcsm", "minfill"]),
        (&["--drop-fill-up-to", "500"], &["--drop-fill-up-to"]),
        (&["--no-drop-fill"], &["--no-drop-fill", "minfill"]),
        (
            &["--recombine-up-to", "500"],
            &["--recombine-up-to", "minfill"],
        ),
        (&["--no-recombine"], &["--no-recombine", "minfill"]),
        (&["--merge-up-to", "500"], &["--merge-up-to", "minfill"]),
        (&["--no-merge"], &["--no-merge", "minfill"]),
        (
            &["--local-merge-up-to", "500"],
            &["--local-merge-up-to", "minfill"],
        ),
        (&["--no-local-merge"], &["--no-local-merge", "minfill"]),
        (&["--hedge-dims", "1,2"], &["--hedge-dims"]),
        (&["--hedge-random", "2"], &["--hedge-random"]),
        (&["--hedge-reserve", "0.5"], &["--hedge-reserve"]),
        (&["--capped-restarts"], &["--capped-restarts", "minfill"]),
        (&["--sample-band", "1"], &["--sample-band", "minfill"]),
        (
            &["--sample-band-alternate"],
            &["--sample-band-alternate", "minfill"],
        ),
        (
            &["--sampling-patience", "50"],
            &["--sampling-patience", "minfill"],
        ),
        (
            &["--expensive-orders-up-to", "50000"],
            &["--expensive-orders-up-to", "minfill"],
        ),
    ];
    for &(tail, expected) in cases {
        let mut flags = vec!["--order", "minfill"];
        flags.extend_from_slice(tail);
        let mut want = expected.to_vec();
        want.push("portfolio");
        assert_refused_with(&flags, &want);
    }
}

#[test]
fn conflicting_and_out_of_range_hedge_or_stage_flags_are_refused() {
    assert_conflicting_stage_and_sampling_flags_refused();
    assert_invalid_hedge_flags_refused();
}

fn assert_conflicting_stage_and_sampling_flags_refused() {
    let cases: &[(&[&str], &[&str])] = &[
        (
            &["--order", "portfolio", "--mcs-up-to", "500", "--no-mcs"],
            &["--mcs-up-to", "--no-mcs", "give one"],
        ),
        (
            &["--order", "portfolio", "--mcsm-up-to", "500", "--no-mcsm"],
            &["--mcsm-up-to", "--no-mcsm", "give one"],
        ),
        (
            &[
                "--order",
                "portfolio",
                "--drop-fill-up-to",
                "500",
                "--no-drop-fill",
            ],
            &["--drop-fill-up-to", "--no-drop-fill", "give one"],
        ),
        (
            &[
                "--order",
                "portfolio",
                "--budget",
                "100",
                "--recombine-up-to",
                "500",
                "--no-recombine",
            ],
            &["--recombine-up-to", "--no-recombine", "give one"],
        ),
        (
            &[
                "--order",
                "portfolio",
                "--budget",
                "100",
                "--merge-up-to",
                "500",
                "--no-merge",
            ],
            &["--merge-up-to", "--no-merge", "give one"],
        ),
        (
            &[
                "--order",
                "portfolio",
                "--budget",
                "100",
                "--local-merge-up-to",
                "500",
                "--no-local-merge",
            ],
            &["--local-merge-up-to", "--no-local-merge", "give one"],
        ),
        (
            &[
                "--order",
                "portfolio",
                "--budget",
                "100",
                "--bipartite-lift-rate",
                "150",
                "--no-bipartite-lift",
            ],
            &["--bipartite-lift-rate", "--no-bipartite-lift"],
        ),
        (
            &[
                "--order",
                "portfolio",
                "--sampling-patience",
                "50",
                "--no-sampling-patience",
            ],
            &["--sampling-patience", "--no-sampling-patience"],
        ),
        (
            &[
                "--order",
                "portfolio",
                "--sample-band",
                "0",
                "--sample-band-alternate",
            ],
            &["--sample-band-alternate", "--sample-band 0"],
        ),
        (
            &["--order", "flowcutter", "--steps", "10", "--budget", "10"],
            &["--steps", "--budget"],
        ),
    ];
    for &(flags, expected) in cases {
        assert_refused_with(flags, expected);
    }
}

fn assert_invalid_hedge_flags_refused() {
    let cases: &[(&[&str], &[&str])] = &[
        (&["--hedge-dims", "1,9"], &["--hedge-dims", "1..=8"]),
        (&["--hedge-dims", "2,2"], &["--hedge-dims", "twice"]),
        (&["--hedge-dims", ""], &["--hedge-dims", "1..=8"]),
        (
            &["--hedge-dims", "1,2", "--hedge-random", "2"],
            &["--hedge-dims", "--hedge-random", "give one"],
        ),
        (
            &["--no-hedge", "--hedge-dims", "1,2"],
            &["--hedge-dims", "--no-hedge", "give one"],
        ),
        (&["--hedge-random", "0"], &["--hedge-random", "1..=8"]),
        (&["--hedge-random", "9"], &["--hedge-random", "1..=8"]),
        (
            &["--no-hedge", "--hedge-random", "2"],
            &["--hedge-random", "--no-hedge", "give one"],
        ),
        (
            &["--hedge-dims", "3", "--hedge-reserve", "0.5"],
            &["--hedge-reserve", "after the first", "two or more stages"],
        ),
        (
            &["--hedge-random", "1", "--hedge-reserve", "0.5"],
            &["--hedge-reserve", "two or more stages"],
        ),
        (
            &["--hedge-dims", "1,2", "--hedge-reserve", "0"],
            &["--hedge-reserve", "0 < f <= 1"],
        ),
        (
            &["--hedge-dims", "1,2", "--hedge-reserve", "NaN"],
            &["--hedge-reserve", "0 < f <= 1"],
        ),
        (
            &["--hedge-random", "2", "--hedge-reserve", "1.5"],
            &["--hedge-reserve", "0 < f <= 1"],
        ),
        (
            &["--hedge-dims", "1,2", "--hedge-reserve", "half"],
            &["--hedge-reserve", "such as 0.5"],
        ),
        (
            &["--no-hedge", "--hedge-reserve", "0.5"],
            &["--hedge-reserve", "--no-hedge", "give one"],
        ),
    ];
    for &(tail, expected) in cases {
        let mut flags = vec!["--order", "portfolio"];
        flags.extend_from_slice(tail);
        assert_refused_with(&flags, expected);
    }
}

#[test]
fn budget_dependent_and_malformed_cli_flags_are_refused() {
    let portfolio_budget_flags: &[(&[&str], &str)] = &[
        (&["--hard-budget", "10"], "--hard-budget"),
        (&["--capped-restarts"], "--capped-restarts"),
        (&["--no-bipartite-lift"], "--no-bipartite-lift"),
        (&["--bipartite-lift-rate", "150"], "--bipartite-lift-rate"),
        (&["--recombine-up-to", "500"], "--recombine-up-to"),
        (&["--no-recombine"], "--no-recombine"),
        (&["--merge-up-to", "500"], "--merge-up-to"),
        (&["--no-merge"], "--no-merge"),
        (&["--local-merge-up-to", "500"], "--local-merge-up-to"),
        (&["--no-local-merge"], "--no-local-merge"),
        (
            &["--hedge-dims", "1,2", "--hedge-reserve", "0.5"],
            "--hedge-reserve",
        ),
    ];
    for &(tail, name) in portfolio_budget_flags {
        let mut flags = vec!["--order", "portfolio"];
        flags.extend_from_slice(tail);
        assert_refused_with(&flags, &[name, "--budget"]);
    }

    let cases: &[(&[&str], &[&str])] = &[
        (
            &["--order", "minfill", "--weights", "w.txt"],
            &["--weights", "--ties sample"],
        ),
        (
            &[
                "--order",
                "portfolio",
                "--budget",
                "20",
                "--hard-budget",
                "10",
            ],
            &["--hard-budget", "--budget", "at least"],
        ),
        (
            &[
                "--order",
                "portfolio",
                "--budget",
                "20",
                "--hard-budget",
                "0",
            ],
            &["--hard-budget", "positive"],
        ),
        (
            &["--order", "flowcutter", "--steps", "0"],
            &["--steps", "positive"],
        ),
        (
            &["--order", "portfolio", "--sampling-patience", "0"],
            &["--sampling-patience", "positive"],
        ),
        (&["--order", "minfill", "--ties", "salt"], &["--ties"]),
        (
            &["--order", "minfill", "--budget", "0"],
            &["--budget", "positive"],
        ),
        (&["--order", "treewidth"], &["--order"]),
        (&[], &["no input graph"]),
    ];
    for &(flags, expected) in cases {
        assert_refused_with(flags, expected);
    }
}

#[test]
fn missing_values_unknown_flags_duplicate_inputs_and_bad_rates_exit_two() {
    let cases: &[(&[&str], &[&str])] = &[
        (&["--out"], &["--out", "needs a value"]),
        (&["--order"], &["--order", "needs a value"]),
        (&["--budget"], &["--budget", "needs a value"]),
        (&["--seed"], &["--seed", "needs a value"]),
        (&["--weights"], &["--weights", "needs a value"]),
        (&["--steps"], &["--steps", "needs a value"]),
        (
            &["--does-not-exist"],
            &["unknown option", "--does-not-exist"],
        ),
        (&["extra.gr"], &["more than one input graph"]),
        (
            &[
                "--order",
                "portfolio",
                "--budget",
                "100",
                "--bipartite-lift-rate",
                "NaN",
            ],
            &["--bipartite-lift-rate", "above zero"],
        ),
        (
            &[
                "--order",
                "portfolio",
                "--budget",
                "100",
                "--bipartite-lift-rate",
                "0",
            ],
            &["--bipartite-lift-rate", "above zero"],
        ),
        (
            &[
                "--order",
                "portfolio",
                "--budget",
                "100",
                "--bipartite-lift-rate",
                "text",
            ],
            &["--bipartite-lift-rate", "above zero"],
        ),
    ];
    for &(flags, expected) in cases {
        assert_refused_with(flags, expected);
    }
}

/// A gate wider than the vertex counts the library takes is a usage error,
/// not a value quietly cut down to the largest it holds.
#[test]
fn a_vertex_gate_past_the_range_is_refused() {
    for flag in [
        "--mcs-up-to",
        "--mcsm-up-to",
        "--drop-fill-up-to",
        "--recombine-up-to",
        "--merge-up-to",
        "--local-merge-up-to",
    ] {
        assert_refused_with(
            &["--order", "portfolio", flag, "5000000000"],
            &[flag, "vertex count"],
        );
    }
}

/// The library's own band is not zero, so alternating without `--sample-band`
/// alternates between the minimum and that band and is a run, not a usage
/// error.
#[test]
fn alternating_without_a_band_of_its_own_runs() {
    let out = goatd(
        &["-", "--order", "portfolio", "--sample-band-alternate"],
        Some(&grid_gr()),
    );
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr_of(&out));
}

#[test]
fn reading_graph_and_weights_both_from_stdin_is_refused() {
    let out = goatd(
        &[
            "-",
            "--order",
            "minfill",
            "--ties",
            "sample",
            "--weights",
            "-",
        ],
        Some(&grid_gr()),
    );
    assert_eq!(out.status.code(), Some(2), "stderr: {}", stderr_of(&out));
    let err = stderr_of(&out);
    assert!(
        err.contains("\"-\"") && err.contains("--weights -"),
        "expected both \"-\" and --weights - in: {err}"
    );
}

#[test]
fn refine_is_allowed_when_portfolio_budget_cannot_run_flowcutter() {
    let out = goatd(
        &["-", "--order", "portfolio", "--budget", "10", "--refine"],
        Some(&grid_gr()),
    );
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr_of(&out));
    let td = TreeDecomposition::from_td(&String::from_utf8_lossy(&out.stdout))
        .expect("the CLI writes a .td");
    td.validate(&Graph::from_gr(&grid_gr()).expect("the fixture parses"))
        .expect("the CLI writes a valid decomposition");
}
