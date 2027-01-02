use std::process::Output;

use goatd::{Graph, TreeDecomposition};

use crate::{SCHEDULE_BUDGET, goatd, grid_gr, stderr_of};

#[test]
fn the_trace_names_the_candidate_the_decomposition_came_from() {
    let out = goatd(
        &[
            "-",
            "--order",
            "portfolio",
            "--budget",
            SCHEDULE_BUDGET,
            "--capped-restarts",
            "--trace",
        ],
        Some(&grid_gr()),
    );

    assert!(out.status.success(), "{}", stderr_of(&out));
    let err = stderr_of(&out);
    let mut candidates: Vec<&str> = Vec::new();
    let mut winner = None;
    for line in err.lines() {
        if let Some(rest) = line.strip_prefix("c trace winner candidate=") {
            winner = Some(rest);
        } else if let Some(rest) = line.strip_prefix("c trace candidate=") {
            candidates.push(rest);
        }
    }
    assert!(candidates.len() > 3, "one line per candidate: {err}");
    assert!(
        candidates.iter().any(|line| line.starts_with("min-fill ")),
        "{err}"
    );
    assert!(
        candidates.iter().any(|line| line.starts_with("sample ")),
        "{err}"
    );
    for line in &candidates {
        assert!(
            line.contains(" width=") || line.contains(" outcome="),
            "a candidate line says what it produced: {line}"
        );
        if line.contains(" width=") {
            assert!(
                line.contains(" bag-mass=") && line.contains(" max-separator="),
                "a produced candidate carries its shape numbers: {line}"
            );
        }
    }
    let winner = winner.expect("a winner line");
    assert!(
        candidates.iter().any(|line| {
            line.strip_prefix(winner)
                .is_some_and(|rest| rest.starts_with(" width="))
        }),
        "the winner must match a candidate's full identity: {winner}\n{err}"
    );

    let out = goatd(
        &[
            "-",
            "--order",
            "portfolio",
            "--budget",
            SCHEDULE_BUDGET,
            "--capped-restarts",
        ],
        Some(&grid_gr()),
    );
    let err = stderr_of(&out);
    assert!(!err.contains("c trace"), "no trace without the flag: {err}");
}

/// The grid is bipartite, so the lift would take a share of the window and
/// leave the hedge fewer stages than it counts here; this is about the hedge,
/// so the lift is off.
#[test]
fn the_default_portfolio_hedges_and_no_hedge_turns_that_off() {
    let out = goatd(
        &[
            "-",
            "--order",
            "portfolio",
            "--budget",
            SCHEDULE_BUDGET,
            "--capped-restarts",
            "--no-bipartite-lift",
            "--trace",
        ],
        Some(&grid_gr()),
    );

    assert!(out.status.success(), "{}", stderr_of(&out));
    let err = stderr_of(&out);
    let mut modified: Vec<&str> = Vec::new();
    let mut diverse = 0usize;
    for line in err.lines() {
        let Some(rest) = line.strip_prefix("c trace candidate=") else {
            continue;
        };
        if rest.starts_with("sample ") {
            assert!(
                rest.contains(" pass=plain"),
                "every restart stays plain: {line}"
            );
        } else if rest.contains(" pass=modified") {
            let stage = rest.split(' ').next().expect("a stage name");
            if stage.starts_with("diverse:") {
                diverse += 1;
            } else {
                modified.push(stage);
            }
        }
    }
    assert_eq!(
        modified,
        ["min-degree", "min-fill", "min-degree"].repeat(8),
        "each of the eight default stages runs the fixed orders that read \
         weights again on its own ranking: {err}"
    );
    assert_eq!(
        diverse,
        8 * 46,
        "and the diverse pass again on that ranking: {err}"
    );

    let out = goatd(
        &[
            "-",
            "--order",
            "portfolio",
            "--budget",
            SCHEDULE_BUDGET,
            "--capped-restarts",
            "--no-hedge",
            "--no-bipartite-lift",
            "--trace",
        ],
        Some(&grid_gr()),
    );

    assert!(out.status.success(), "{}", stderr_of(&out));
    let err = stderr_of(&out);
    assert!(err.contains("c trace candidate="), "{err}");
    assert!(
        !err.contains(" pass="),
        "one pass, so no pass to name: {err}"
    );
}

/// The trace lines of a run, without the times, so two runs' candidates can be
/// compared.
fn trace_candidates(out: &Output) -> Vec<String> {
    stderr_of(out)
        .lines()
        .filter(|line| line.starts_with("c trace"))
        .map(|line| {
            line.split(' ')
                .filter(|field| !field.starts_with("ms="))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

fn modified_fixed_orders(out: &Output, index: usize) -> Vec<String> {
    let label = if index == 0 {
        " pass=modified ".to_string()
    } else {
        format!(" pass=modified:{index} ")
    };
    stderr_of(out)
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("c trace candidate=")?;
            let (stage, tail) = rest.split_once(' ')?;
            (format!(" {tail} ").contains(&label) && !stage.starts_with("diverse:"))
                .then(|| stage.to_string())
        })
        .collect()
}

fn restart_seeds(out: &Output) -> Vec<String> {
    stderr_of(out)
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("c trace candidate=sample seed=")?;
            Some(rest.split(' ').next()?.to_string())
        })
        .collect()
}

fn assert_modified_stage_count(out: &Output, stages: usize) {
    let err = stderr_of(out);
    for index in 0..stages {
        assert_eq!(
            modified_fixed_orders(out, index),
            ["min-degree", "min-fill", "min-degree"],
            "stage {index}: {err}"
        );
    }
    assert!(
        modified_fixed_orders(out, stages).is_empty(),
        "expected {stages} stages: {err}"
    );
}

#[test]
fn hedge_dims_spelling_the_default_series_runs_the_default_hedge() {
    let default = goatd(
        &["-", "--order", "portfolio", "--seed", "7", "--trace"],
        Some(&grid_gr()),
    );
    let spelled = goatd(
        &[
            "-",
            "--order",
            "portfolio",
            "--seed",
            "7",
            "--trace",
            "--hedge-dims",
            "3,1,2,4,8,5,6,7",
        ],
        Some(&grid_gr()),
    );

    assert!(default.status.success(), "{}", stderr_of(&default));
    assert!(spelled.status.success(), "{}", stderr_of(&spelled));
    assert!(!spelled.stdout.is_empty(), "no decomposition on stdout");
    assert_eq!(default.stdout, spelled.stdout);
    assert_eq!(trace_candidates(&default), trace_candidates(&spelled));
    assert_modified_stage_count(&default, 8);
}

#[test]
fn one_dimension_in_hedge_dims_runs_that_dimension_and_nothing_else() {
    let three = goatd(
        &[
            "-",
            "--order",
            "portfolio",
            "--seed",
            "7",
            "--trace",
            "--hedge-dims",
            "3",
        ],
        Some(&grid_gr()),
    );

    assert!(three.status.success(), "{}", stderr_of(&three));
    assert_modified_stage_count(&three, 1);
}

#[test]
fn hedge_dims_runs_one_weighted_stage_per_dimension() {
    let out = goatd(
        &[
            "-",
            "--order",
            "portfolio",
            "--budget",
            SCHEDULE_BUDGET,
            "--capped-restarts",
            "--trace",
            "--hedge-dims",
            "1,2,3",
        ],
        Some(&grid_gr()),
    );

    assert!(out.status.success(), "{}", stderr_of(&out));
    let err = stderr_of(&out);
    assert_modified_stage_count(&out, 3);
    for line in err.lines() {
        let Some(rest) = line.strip_prefix("c trace candidate=sample ") else {
            continue;
        };
        assert!(
            rest.contains(" pass=plain"),
            "a restart went modified: {line}"
        );
    }
}

#[test]
fn hedge_random_runs_one_stage_per_draw_and_costs_what_the_rankings_cost() {
    let random = goatd(
        &[
            "-",
            "--order",
            "portfolio",
            "--budget",
            SCHEDULE_BUDGET,
            "--capped-restarts",
            "--trace",
            "--hedge-random",
            "2",
        ],
        Some(&grid_gr()),
    );
    let ranked = goatd(
        &[
            "-",
            "--order",
            "portfolio",
            "--budget",
            SCHEDULE_BUDGET,
            "--capped-restarts",
            "--trace",
            "--hedge-dims",
            "1,2",
        ],
        Some(&grid_gr()),
    );

    assert!(random.status.success(), "{}", stderr_of(&random));
    assert!(ranked.status.success(), "{}", stderr_of(&ranked));
    assert_modified_stage_count(&random, 2);
    assert_eq!(
        trace_candidates(&random).len(),
        trace_candidates(&ranked).len(),
        "the control runs as many candidates as the rankings do",
    );
}

#[test]
fn a_reserve_the_stages_cannot_fit_in_leaves_the_budget_to_the_restarts() {
    let reserved = goatd(
        &[
            "-",
            "--order",
            "portfolio",
            "--budget",
            "500",
            "--capped-restarts",
            "--trace",
            "--hedge-dims",
            "1,2,3",
            "--hedge-reserve",
            "0.000000001",
        ],
        Some(&grid_gr()),
    );
    let unhedged = goatd(
        &[
            "-",
            "--order",
            "portfolio",
            "--budget",
            "500",
            "--capped-restarts",
            "--trace",
            "--no-hedge",
        ],
        Some(&grid_gr()),
    );

    assert!(reserved.status.success(), "{}", stderr_of(&reserved));
    assert!(unhedged.status.success(), "{}", stderr_of(&unhedged));
    let err = stderr_of(&reserved);
    let skipped: Vec<&str> = err
        .lines()
        .filter(|line| line.starts_with("c trace candidate=weighted-stage "))
        .collect();

    assert_eq!(skipped.len(), 2, "one line per stage left unrun: {err}");
    for (index, line) in skipped.iter().enumerate() {
        let pass = format!(" pass=modified:{} ", index + 1);
        assert!(
            format!("{line} ").contains(&pass),
            "the line names its stage: {line}"
        );
        assert!(
            line.contains(" outcome=skipped projected=")
                && line.contains(" spent=")
                && line.contains(" allowance="),
            "the line carries the numbers the rule read: {line}"
        );
    }
    assert_eq!(
        modified_fixed_orders(&reserved, 0),
        ["min-degree", "min-fill", "min-degree"],
        "the first stage ran its candidates: {err}"
    );
    for index in [1, 2] {
        assert!(
            modified_fixed_orders(&reserved, index)
                .iter()
                .all(|stage| stage == "weighted-stage"),
            "a refused stage ran a candidate: {err}"
        );
    }

    let seeds = restart_seeds(&reserved);
    assert!(!seeds.is_empty(), "no restart ran: {err}");
    let plain = restart_seeds(&unhedged);
    assert!(
        plain.starts_with(&seeds),
        "the restarts left the sequence a portfolio without a hedge runs: \
         {seeds:?} against {plain:?}",
    );
}

#[test]
fn the_reserve_applies_to_the_default_series_without_a_dimension_flag() {
    let reserved = goatd(
        &[
            "-",
            "--order",
            "portfolio",
            "--budget",
            SCHEDULE_BUDGET,
            "--capped-restarts",
            "--trace",
            "--hedge-reserve",
            "1.0",
        ],
        Some(&grid_gr()),
    );

    assert!(reserved.status.success(), "{}", stderr_of(&reserved));
    assert_modified_stage_count(&reserved, 8);
}

#[test]
fn a_reserve_that_holds_the_stages_runs_all_of_them() {
    let reserved = goatd(
        &[
            "-",
            "--order",
            "portfolio",
            "--budget",
            SCHEDULE_BUDGET,
            "--capped-restarts",
            "--trace",
            "--hedge-dims",
            "1,2,3",
            "--hedge-reserve",
            "1.0",
        ],
        Some(&grid_gr()),
    );
    let default = goatd(
        &[
            "-",
            "--order",
            "portfolio",
            "--budget",
            SCHEDULE_BUDGET,
            "--capped-restarts",
            "--trace",
            "--hedge-dims",
            "1,2,3",
        ],
        Some(&grid_gr()),
    );

    assert!(reserved.status.success(), "{}", stderr_of(&reserved));
    assert_modified_stage_count(&reserved, 3);
    assert!(
        !stderr_of(&reserved).contains("outcome=skipped"),
        "nothing was refused: {}",
        stderr_of(&reserved)
    );
    assert_eq!(
        trace_candidates(&reserved),
        trace_candidates(&default),
        "the default reserve holds three stages on a graph this size",
    );
}

fn traced_portfolio(extra: &[&str]) -> String {
    let mut args = vec!["-", "--order", "portfolio", "--budget", "500", "--trace"];
    args.extend_from_slice(extra);
    let out = goatd(&args, Some(&grid_gr()));
    assert!(out.status.success(), "{}", stderr_of(&out));
    stderr_of(&out)
}

#[test]
fn the_portfolio_runs_an_mcs_m_candidate_and_no_mcsm_turns_it_off() {
    let with = traced_portfolio(&[]);
    assert!(with.contains("candidate=minimal-triangulation"), "{with}");

    let without = traced_portfolio(&["--no-mcsm"]);
    assert!(
        !without.contains("candidate=minimal-triangulation"),
        "{without}"
    );
}

#[test]
fn a_zero_gate_leaves_the_mcs_m_candidate_unrun() {
    let err = traced_portfolio(&["--mcsm-up-to", "0"]);
    assert!(!err.contains("candidate=minimal-triangulation"), "{err}");
}

#[test]
fn the_fill_dropping_pass_leaves_a_valid_decomposition() {
    for extra in [&["--no-drop-fill"][..], &["--drop-fill-up-to", "1000"][..]] {
        let mut args = vec!["-", "--order", "portfolio", "--budget", "500"];
        args.extend_from_slice(extra);
        let out = goatd(&args, Some(&grid_gr()));
        assert!(out.status.success(), "{}", stderr_of(&out));
        let td = TreeDecomposition::from_td(&String::from_utf8_lossy(&out.stdout))
            .expect("the CLI writes a .td");
        td.validate(&Graph::from_gr(&grid_gr()).expect("the fixture parses"))
            .expect("the CLI writes a decomposition of its input");
    }
}

#[test]
fn the_portfolio_runs_a_maximum_cardinality_candidate_and_no_mcs_turns_it_off() {
    let with = traced_portfolio(&[]);
    assert!(with.contains("candidate=maximum-cardinality"), "{with}");

    let without = traced_portfolio(&["--no-mcs"]);
    assert!(
        !without.contains("candidate=maximum-cardinality"),
        "{without}"
    );
    assert!(
        without.contains("candidate=minimal-triangulation"),
        "--no-mcs leaves the MCS-M candidate alone: {without}",
    );
}

#[test]
fn a_zero_gate_leaves_the_maximum_cardinality_candidate_unrun() {
    let err = traced_portfolio(&["--mcs-up-to", "0"]);
    assert!(!err.contains("candidate=maximum-cardinality"), "{err}");
}

#[test]
fn sampling_patience_emits_sampling_stopped_trace_line() {
    let out = goatd(
        &[
            "-",
            "--order",
            "portfolio",
            "--budget",
            SCHEDULE_BUDGET,
            "--capped-restarts",
            "--no-hedge",
            "--no-bipartite-lift",
            "--sampling-patience",
            "10",
            "--trace",
        ],
        Some(&grid_gr()),
    );
    assert!(out.status.success(), "{}", stderr_of(&out));
    let err = stderr_of(&out);
    assert!(
        err.contains("candidate=sampled-restarts") && err.contains("outcome=sampling-stopped"),
        "expected SamplingStopped trace line: {err}"
    );
    let td = TreeDecomposition::from_td(&String::from_utf8_lossy(&out.stdout))
        .expect("the CLI writes a .td");
    td.validate(&Graph::from_gr(&grid_gr()).expect("the fixture parses"))
        .expect("the decomposition is valid");
}

#[test]
fn closing_stage_disable_flags_suppress_their_trace_stages() {
    for (flag, absent_stage) in [
        ("--no-recombine", "candidate=recombined"),
        ("--no-merge", "candidate=merged"),
        ("--no-local-merge", "candidate=locally-merged"),
        ("--no-bipartite-lift", "candidate=bipartite-lift"),
    ] {
        let err = traced_portfolio(&["--capped-restarts", "--no-hedge", flag]);
        assert!(
            !err.contains(absent_stage),
            "{flag} must suppress {absent_stage}: {err}"
        );
    }
}

#[test]
fn the_trace_winner_names_the_pass_for_hedged_winners() {
    let mut edges = Vec::new();
    for r in 0..6u32 {
        for c in 0..6u32 {
            let v = r * 6 + c;
            edges.push((v, r * 6 + (c + 1) % 6));
            edges.push((v, ((r + 1) % 6) * 6 + c));
        }
    }
    let gr = Graph::new(36, edges).to_gr();
    let out = goatd(
        &[
            "-",
            "--order",
            "portfolio",
            "--no-drop-fill",
            "--no-mcs",
            "--no-mcsm",
            "--trace",
        ],
        Some(&gr),
    );
    assert!(out.status.success(), "{}", stderr_of(&out));
    let err = stderr_of(&out);
    let mut candidates = Vec::new();
    let mut winner = None;
    for line in err.lines() {
        if let Some(rest) = line.strip_prefix("c trace winner candidate=") {
            winner = Some(rest);
        } else if let Some(rest) = line.strip_prefix("c trace candidate=") {
            candidates.push(rest);
        }
    }
    let winner = winner.expect("a winner line");
    assert!(
        winner.contains(" pass="),
        "expected a hedged winner with pass=: {winner}\n{err}"
    );
    assert!(
        candidates.iter().any(|line| {
            line.strip_prefix(winner)
                .is_some_and(|rest| rest.starts_with(" width="))
        }),
        "winner must match a candidate line including pass=: {winner}\n{err}"
    );
}
