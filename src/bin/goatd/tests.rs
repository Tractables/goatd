use std::time::Duration;

use goatd::portfolio::{Hedge, HedgeSeries, PortfolioConfig, SamplingPatience};

use crate::cli::{Args, CliError, Method, STAGE_GATE_SPECS, USAGE, parse_args};

fn parse(args: &[&str]) -> Result<Args, CliError> {
    let owned: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    parse_args(&owned)
}

fn expect_usage(args: &[&str]) -> String {
    match parse(args) {
        Err(CliError::Usage(msg)) => msg,
        other => panic!("expected CliError::Usage for {args:?}, got {other:?}"),
    }
}

#[test]
fn help_flags_return_cli_error_help_even_before_invalid_args() {
    assert_eq!(parse(&["-h"]).unwrap_err(), CliError::Help);
    assert_eq!(parse(&["--help"]).unwrap_err(), CliError::Help);
    assert_eq!(
        parse(&["-h", "--unknown-flag"]).unwrap_err(),
        CliError::Help
    );
}

#[test]
fn stage_gate_table_matches_usage_inert_order_conflicts_and_budget_rules() {
    let non_portfolio_orders = [
        "minfill",
        "mindegree",
        "nested-dissection",
        "flowcutter",
        "merge-loop",
    ];
    for spec in &STAGE_GATE_SPECS {
        assert!(
            USAGE.contains(spec.up_to_flag),
            "USAGE must document {}",
            spec.up_to_flag
        );
        assert!(
            USAGE.contains(spec.off_flag),
            "USAGE must document {}",
            spec.off_flag
        );

        for order in non_portfolio_orders {
            let err_up = expect_usage(&["g.gr", "--order", order, spec.up_to_flag, "50"]);
            assert!(
                err_up.contains(spec.up_to_flag)
                    && err_up.contains(order)
                    && err_up.contains("portfolio"),
                "{err_up}"
            );
            let err_off = expect_usage(&["g.gr", "--order", order, spec.off_flag]);
            assert!(
                err_off.contains(spec.off_flag)
                    && err_off.contains(order)
                    && err_off.contains("portfolio"),
                "{err_off}"
            );
        }

        let conflict = expect_usage(&[
            "g.gr",
            "--budget",
            "200",
            spec.up_to_flag,
            "50",
            spec.off_flag,
        ]);
        assert!(
            conflict.contains(spec.up_to_flag)
                && conflict.contains(spec.off_flag)
                && conflict.contains(spec.stage_name),
            "{conflict}"
        );

        if spec.budget_window.is_some() {
            let no_budget_up = expect_usage(&["g.gr", spec.up_to_flag, "50"]);
            assert!(
                no_budget_up.contains(spec.up_to_flag) && no_budget_up.contains("--budget"),
                "{no_budget_up}"
            );
            let no_budget_off = expect_usage(&["g.gr", spec.off_flag]);
            assert!(
                no_budget_off.contains(spec.off_flag) && no_budget_off.contains("--budget"),
                "{no_budget_off}"
            );
            assert!(parse(&["g.gr", "--budget", "200", spec.up_to_flag, "50"]).is_ok());
            assert!(parse(&["g.gr", "--budget", "200", spec.off_flag]).is_ok());
        } else {
            assert!(parse(&["g.gr", spec.up_to_flag, "50"]).is_ok());
            assert!(parse(&["g.gr", spec.off_flag]).is_ok());
        }
    }
}

#[test]
fn parses_portfolio_flags_into_expected_config() {
    let args = parse(&[
        "g.gr",
        "--budget",
        "250",
        "--hard-budget",
        "600",
        "--hedge-dims",
        "2,4",
        "--hedge-reserve",
        "0.25",
        "--mcs-up-to",
        "100",
        "--no-mcsm",
        "--drop-fill-up-to",
        "500",
        "--no-recombine",
        "--merge-up-to",
        "300",
        "--no-local-merge",
        "--bipartite-lift-rate",
        "42.5",
        "--capped-restarts",
        "--sample-band",
        "5",
        "--sample-band-alternate",
        "--sampling-patience",
        "40",
        "--expensive-orders-up-to",
        "12345",
        "--trace",
    ])
    .expect("valid portfolio invocation");

    assert_eq!(args.input, "g.gr");
    assert_eq!(args.order, Method::Portfolio);
    assert!(args.trace);
    let expected = PortfolioConfig::standard_with_budget(Duration::from_millis(250))
        .with_hard_budget(Duration::from_millis(600))
        .with_hedge(Hedge::Passes(HedgeSeries::eccentricity_dims(&[2, 4])))
        .with_hedge_reserve(0.25)
        .with_maximum_cardinality(100)
        .without_minimal_triangulation()
        .with_triangulation_refinement(500)
        .without_recombination()
        .with_merge_loop(300)
        .without_local_merge()
        .with_bipartite_lift_rate(42.5)
        .with_restarts_to_deadline(false)
        .with_sample_band(5)
        .with_sample_band_alternate(true)
        .with_sampling_patience(SamplingPatience::Halving { min_restarts: 40 })
        .with_expensive_orders_up_to(12345);
    assert_eq!(args.portfolio, expected);
}

#[test]
fn rejects_missing_values_invalid_numbers_unknown_options_and_duplicate_inputs() {
    assert!(expect_usage(&[]).contains("no input graph"));
    assert!(expect_usage(&["a.gr", "b.gr"]).contains("more than one input graph"));
    assert!(expect_usage(&["g.gr", "--bogus"]).contains("unknown option"));
    assert!(expect_usage(&["g.gr", "--out"]).contains("needs a value"));
    assert!(expect_usage(&["g.gr", "--budget"]).contains("needs a value"));
    assert!(expect_usage(&["g.gr", "--budget", "0"]).contains("positive"));
    assert!(expect_usage(&["g.gr", "--budget", "100", "--hard-budget", "0"]).contains("positive"));
    assert!(expect_usage(&["g.gr", "--order", "flowcutter", "--steps", "0"]).contains("positive"));
    assert!(expect_usage(&["g.gr", "--hedge-random", "0"]).contains("1..="));
    assert!(expect_usage(&["g.gr", "--hedge-random", "9"]).contains("1..="));
    assert!(
        expect_usage(&["g.gr", "--budget", "100", "--hedge-reserve", "NaN"]).contains("0 < f <= 1")
    );
    assert!(
        expect_usage(&["g.gr", "--budget", "100", "--hedge-reserve", "0"]).contains("0 < f <= 1")
    );
    assert!(
        expect_usage(&["g.gr", "--budget", "100", "--hedge-reserve", "abc"]).contains("0 < f <= 1")
    );
    assert!(
        expect_usage(&["g.gr", "--budget", "100", "--bipartite-lift-rate", "NaN"])
            .contains("above zero")
    );
    assert!(
        expect_usage(&["g.gr", "--budget", "100", "--bipartite-lift-rate", "0"])
            .contains("above zero")
    );
    assert!(
        expect_usage(&["g.gr", "--budget", "100", "--bipartite-lift-rate", "text"])
            .contains("above zero")
    );
    assert!(expect_usage(&["g.gr", "--sampling-patience", "0"]).contains("positive restart floor"));
}
