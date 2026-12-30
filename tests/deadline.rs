//! A wall cutoff bounds a metered solve without changing one it does not reach.

use std::time::{Duration, Instant};

use goatd::Graph;
use goatd::deadline::{WallGuard, wall_cutoff};
use goatd::meter::{arm, units_spent};
use goatd::portfolio::{PortfolioConfig, decompose};

/// A grid large enough that a ten-second portfolio keeps going for seconds.
fn grid(side: u32) -> Graph {
    let mut edges = Vec::new();
    for row in 0..side {
        for col in 0..side {
            let vertex = row * side + col;
            if col + 1 < side {
                edges.push((vertex, vertex + 1));
            }
            if row + 1 < side {
                edges.push((vertex, vertex + side));
            }
        }
    }
    Graph::new(side * side, edges)
}

#[test]
fn nested_cutoffs_keep_the_earliest_and_restore_on_drop() {
    let soon = Instant::now() + Duration::from_secs(60);
    let later = soon + Duration::from_secs(60);

    assert_eq!(wall_cutoff(), None);
    {
        let _outer = WallGuard::new(Some(soon));
        {
            let _inner = WallGuard::new(Some(later));
            assert_eq!(wall_cutoff(), Some(soon));
            let _none = WallGuard::new(None);
            assert_eq!(wall_cutoff(), Some(soon));
        }
        assert_eq!(wall_cutoff(), Some(soon));
    }
    assert_eq!(wall_cutoff(), None);
}

#[test]
fn a_passed_cutoff_ends_a_metered_portfolio_with_a_decomposition() {
    let graph = grid(60);
    let weights = vec![1; graph.num_vertices() as usize];
    let config = PortfolioConfig::standard_with_budget(Duration::from_secs(10));

    let started = Instant::now();
    let result = {
        let _meter = arm(Instant::now());
        let _cutoff = WallGuard::new(Some(Instant::now()));
        decompose(&graph, &weights, 0, config)
    };
    let elapsed = started.elapsed();

    result
        .expect("the portfolio still returns a decomposition")
        .validate(&graph)
        .expect("the decomposition it returns is valid for the graph");
    assert!(
        elapsed < Duration::from_secs(5),
        "a run past its cutoff returns well inside its budget, took {elapsed:?}",
    );
}

#[test]
fn out_of_order_drops_do_not_leak_a_wall_cutoff() {
    let now = Instant::now();
    let expired = now.checked_sub(Duration::from_millis(1)).unwrap_or(now);
    let soon = now + Duration::from_secs(60);
    let later = soon + Duration::from_secs(60);

    assert_eq!(wall_cutoff(), None);

    let outer = WallGuard::new(Some(expired));
    let inner = WallGuard::new(None);
    assert_eq!(wall_cutoff(), Some(expired));
    drop(outer);
    assert_eq!(wall_cutoff(), None);
    drop(inner);
    assert_eq!(wall_cutoff(), None);

    let first_soon = WallGuard::new(Some(soon));
    let first_later = WallGuard::new(Some(later));
    let second_soon = WallGuard::new(Some(soon));
    assert_eq!(wall_cutoff(), Some(soon));

    drop(first_soon);
    assert_eq!(wall_cutoff(), Some(soon));
    drop(second_soon);
    assert_eq!(wall_cutoff(), Some(later));
    drop(first_later);
    assert_eq!(wall_cutoff(), None);

    let outer_later = WallGuard::new(Some(later));
    let inner_soon = WallGuard::new(Some(soon));
    assert_eq!(wall_cutoff(), Some(soon));
    drop(outer_later);
    assert_eq!(wall_cutoff(), Some(soon));
    drop(inner_soon);
    assert_eq!(wall_cutoff(), None);
}

#[test]
fn an_unexpired_wall_cutoff_does_not_change_a_metered_portfolio() {
    let graph = grid(12);
    let weights = vec![1; graph.num_vertices() as usize];
    let config = PortfolioConfig::standard_with_budget(Duration::from_millis(50));

    let before_plain = units_spent();
    let plain = {
        let _meter = arm(Instant::now());
        decompose(&graph, &weights, 7, config)
            .expect("the metered portfolio returns a decomposition")
    };
    let spent_plain = units_spent() - before_plain;

    let before_guarded = units_spent();
    let guarded = {
        let _meter = arm(Instant::now());
        let _cutoff = WallGuard::new(Some(Instant::now() + Duration::from_secs(600)));
        decompose(&graph, &weights, 7, config)
            .expect("the metered portfolio returns a decomposition under a future cutoff")
    };
    let spent_guarded = units_spent() - before_guarded;

    plain
        .validate(&graph)
        .expect("the decomposition it returns is valid for the graph");
    assert_eq!(guarded, plain);
    assert_eq!(spent_guarded, spent_plain);
    assert!(spent_plain > 0);
}
