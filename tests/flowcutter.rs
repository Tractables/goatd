use std::time::{Duration, Instant};

use goatd::deadline::WallGuard;
use goatd::flowcutter::{Budget, TimeoutBehavior, decompose};
use goatd::meter::{UNITS_PER_MS, arm, units_spent};
use goatd::{Error, Graph, TreeDecomposition};

type GraphAtWidth = (&'static str, u32, &'static [(u32, u32)], u32);

#[test]
fn the_empty_graph_has_an_empty_decomposition() {
    let graph = Graph::new(0, []);
    let decomposition = decompose(&graph, Budget::steps(1, 1)).unwrap();

    assert!(decomposition.bags().is_empty());
    decomposition.validate(&graph).unwrap();
}

#[test]
fn step_budgets_repeat_on_small_graph_families() {
    let shapes: &[GraphAtWidth] = &[
        ("one edge", 2, &[(0, 1)], 1),
        ("a path", 5, &[(0, 1), (1, 2), (2, 3), (3, 4)], 1),
        ("a cycle", 4, &[(0, 1), (1, 2), (2, 3), (3, 0)], 2),
        ("a star", 4, &[(0, 1), (0, 2), (0, 3)], 1),
        (
            "a complete graph",
            4,
            &[(0, 1), (0, 2), (0, 3), (1, 2), (1, 3), (2, 3)],
            3,
        ),
        (
            "two triangles",
            6,
            &[(0, 1), (1, 2), (0, 2), (3, 4), (4, 5), (3, 5)],
            2,
        ),
    ];

    let budget = Budget::steps(10_000, 8);
    for &(shape, num_vertices, edges, width) in shapes {
        let graph = Graph::new(num_vertices, edges.iter().copied());
        let decomposition =
            decompose(&graph, budget).unwrap_or_else(|error| panic!("{shape}: {error}"));
        decomposition.validate(&graph).unwrap();
        assert!(decomposition.treewidth() <= width, "{shape}");

        let repeated = decompose(&graph, budget).unwrap_or_else(|error| panic!("{shape}: {error}"));
        assert_eq!(decomposition, repeated, "{shape}");
    }
}

#[test]
fn zero_work_budgets_are_rejected() {
    let graph = Graph::new(3, [(0, 1), (1, 2)]);
    let timed = decompose(&graph, Budget::timed(Duration::ZERO, None, 12)).unwrap_err();
    let patience = decompose(
        &graph,
        Budget::timed(Duration::from_secs(1), Some(Duration::ZERO), 12),
    )
    .unwrap_err();
    let safety_timeout = decompose(
        &graph,
        Budget::steps(10, 1).with_timeout(Duration::ZERO, None, TimeoutBehavior::StopOnly),
    )
    .unwrap_err();
    let steps = decompose(&graph, Budget::steps(0, 12)).unwrap_err();

    assert!(matches!(timed, Error::InvalidInput(_)));
    assert!(matches!(patience, Error::InvalidInput(_)));
    assert!(matches!(safety_timeout, Error::InvalidInput(_)));
    assert!(matches!(steps, Error::InvalidInput(_)));
}

#[test]
fn work_limits_that_do_not_fit_the_backend_are_rejected() {
    let graph = Graph::new(3, [(0, 1), (1, 2)]);

    assert!(decompose(&graph, Budget::steps(i64::MAX as u64 + 1, 1)).is_err());
    assert!(decompose(&graph, Budget::steps(1, i32::MAX as u32 + 1)).is_err());
    assert!(decompose(&graph, Budget::timed(Duration::MAX, None, 1)).is_err());
}

fn circulant_triples(n: u32) -> Vec<[u32; 3]> {
    let mut triples = Vec::with_capacity(3 * n as usize);
    for vertex in 0..n {
        for (left, right) in [(1, 7), (13, 31), (57, 101)] {
            triples.push([vertex, (vertex + left) % n, (vertex + right) % n]);
        }
    }
    triples
}

fn circulant_graph(n: u32) -> Graph {
    Graph::new(
        n,
        circulant_triples(n)
            .into_iter()
            .flat_map(|[a, b, c]| [(a, b), (a, c), (b, c)]),
    )
}

fn cycle_graph(n: u32) -> Graph {
    Graph::new(n, (0..n).map(|vertex| (vertex, (vertex + 1) % n)))
}

#[test]
fn metered_patience_stops_before_the_timeout_after_the_width_stalls() {
    let graph = cycle_graph(100);
    let before = units_spent();
    let result = {
        let _meter = arm(Instant::now());
        decompose(
            &graph,
            Budget::timed(
                Duration::from_millis(10),
                Some(Duration::from_millis(1)),
                1_000,
            ),
        )
    };
    let spent = units_spent() - before;

    result.unwrap().validate(&graph).unwrap();
    assert!(
        spent < 5 * UNITS_PER_MS,
        "patience spent {spent} work units"
    );
}

#[test]
fn metered_positive_submillisecond_timeout_is_not_treated_as_unmetered() {
    let graph = cycle_graph(50);
    let before = units_spent();
    let result = {
        let _meter = arm(Instant::now());
        decompose(&graph, Budget::timed(Duration::from_nanos(1), None, 100))
    };
    let spent = units_spent() - before;

    assert!(matches!(result, Err(Error::NoDecomposition)));
    assert!(
        spent < UNITS_PER_MS,
        "a one-millisecond work budget spent {spent} units"
    );
}

fn circulant_incidence(n: u32) -> Graph {
    let triples = circulant_triples(n);
    Graph::new(
        n + triples.len() as u32,
        triples.iter().enumerate().flat_map(|(triple, vertices)| {
            vertices
                .iter()
                .map(move |&vertex| (vertex, n + triple as u32))
        }),
    )
}

fn bag_sets(decomposition: &TreeDecomposition) -> Vec<Vec<u32>> {
    decomposition
        .bags()
        .iter()
        .map(|bag| {
            let mut vertices = bag.vertices().to_vec();
            vertices.sort_unstable();
            vertices
        })
        .collect()
}

#[test]
fn an_unreached_stop_only_timeout_preserves_the_step_search() {
    let graph = circulant_incidence(700);
    let unbounded = decompose(&graph, Budget::steps(20_000, 4)).unwrap();
    let bounded = decompose(
        &graph,
        Budget::steps(20_000, 4).with_timeout(
            Duration::from_secs(600),
            None,
            TimeoutBehavior::StopOnly,
        ),
    )
    .unwrap();

    assert_eq!(unbounded.treewidth(), bounded.treewidth());
    assert_eq!(bag_sets(&unbounded), bag_sets(&bounded));
}

#[test]
fn an_adaptive_timeout_still_returns_a_complete_decomposition() {
    let graph = circulant_graph(1_500);
    let decomposition = decompose(
        &graph,
        Budget::steps(20_000, 4).with_timeout(
            Duration::from_millis(1),
            None,
            TimeoutBehavior::AdaptSearch,
        ),
    )
    .unwrap();

    decomposition.validate(&graph).unwrap();
}

#[test]
fn a_standalone_budget_is_the_one_the_command_line_built() {
    let clock = Duration::from_millis(40);
    let patience = Some(Duration::from_millis(150));

    assert_eq!(Budget::standalone(None, Some(7)), Budget::steps(7, 900));
    assert_eq!(
        Budget::standalone(Some(clock), Some(7)),
        Budget::steps(7, 900),
        "a step count wins over a clock"
    );
    assert_eq!(
        Budget::standalone(Some(clock), None),
        Budget::timed(clock, patience, 100_000)
    );
    assert_eq!(
        Budget::standalone(None, None),
        Budget::timed(Duration::from_millis(200), patience, 100_000)
    );
}

/// A `side` by `side` grid: sparse, and big enough that one FlowCutter restart
/// on it takes far longer than the timeout below.
fn grid_graph(side: u32) -> Graph {
    let vertex = |row: u32, column: u32| row * side + column;
    let mut edges = Vec::new();
    for row in 0..side {
        for column in 0..side {
            if row + 1 < side {
                edges.push((vertex(row, column), vertex(row + 1, column)));
            }
            if column + 1 < side {
                edges.push((vertex(row, column), vertex(row, column + 1)));
            }
        }
    }
    Graph::new(side * side, edges)
}

#[test]
fn a_timeout_stops_a_separator_search_that_is_already_running() {
    let graph = grid_graph(250);
    let timeout = Duration::from_millis(50);

    let start = Instant::now();
    let decomposition = decompose(&graph, Budget::timed(timeout, None, 100_000)).unwrap();
    let elapsed = start.elapsed();

    decomposition.validate(&graph).unwrap();
    assert!(
        elapsed < Duration::from_millis(1_500),
        "a {timeout:?} budget returned after {elapsed:?}",
    );
}

#[test]
fn a_passed_wall_cutoff_ends_a_metered_or_step_build_at_its_first_decomposition() {
    // Small enough that its first decomposition is quick beside the other
    // tests, while either budget alone keeps the backend restarting for
    // thousands of iterations; the work budget ignores the wall.
    let graph = grid_graph(100);
    for budget in [
        Budget::timed(Duration::from_secs(600), None, 100_000),
        Budget::steps(1_000_000_000, 100_000),
    ] {
        let start = Instant::now();
        let decomposition = {
            let _meter = arm(Instant::now());
            let _cutoff = WallGuard::new(Some(Instant::now()));
            decompose(&graph, budget).unwrap()
        };
        let elapsed = start.elapsed();

        decomposition.validate(&graph).unwrap();
        assert!(
            elapsed < Duration::from_millis(1_500),
            "{budget:?} under a passed cutoff returned after {elapsed:?}",
        );
    }
}

#[test]
fn a_wall_cutoff_that_does_not_fire_leaves_a_metered_build_unchanged() {
    let graph = circulant_incidence(700);
    let build = |cutoff: Option<Instant>| {
        let _meter = arm(Instant::now());
        let _cutoff = WallGuard::new(cutoff);
        decompose(
            &graph,
            Budget::timed(Duration::from_millis(120), None, 1_000),
        )
        .unwrap()
    };

    let free = build(None);
    let bounded = build(Some(Instant::now() + Duration::from_secs(3_600)));

    assert_eq!(bag_sets(&free), bag_sets(&bounded));
}

#[test]
fn a_very_large_timeout_does_not_overflow_into_an_immediate_stop() {
    let graph = circulant_incidence(700);
    let normal = decompose(&graph, Budget::timed(Duration::from_secs(600), None, 20)).unwrap();
    for timeout in [
        Duration::from_secs(10_000_000_000),
        Duration::from_millis(i64::MAX as u64),
    ] {
        let huge = decompose(&graph, Budget::timed(timeout, None, 20)).unwrap();

        huge.validate(&graph).unwrap();
        assert_eq!(normal.treewidth(), huge.treewidth(), "{timeout:?}");
        assert_eq!(bag_sets(&normal), bag_sets(&huge), "{timeout:?}");
    }
}

#[test]
fn a_far_future_wall_cutoff_does_not_overflow_into_an_immediate_stop() {
    let Some(far_future) = Instant::now().checked_add(Duration::from_secs(400 * 365 * 86_400))
    else {
        return;
    };
    let graph = circulant_incidence(700);
    for budget in [
        Budget::timed(Duration::from_millis(120), None, 1_000),
        Budget::steps(20_000, 20),
    ] {
        let run = |cutoff: Option<Instant>| {
            let before = units_spent();
            let decomposition = {
                let _meter = arm(Instant::now());
                let _cutoff = WallGuard::new(cutoff);
                decompose(&graph, budget).unwrap()
            };
            (decomposition, units_spent() - before)
        };

        let (free, free_units) = run(None);
        let (bounded, bounded_units) = run(Some(far_future));

        bounded.validate(&graph).unwrap();
        assert_eq!(bounded_units, free_units, "{budget:?}");
        assert_eq!(free.treewidth(), bounded.treewidth(), "{budget:?}");
        assert_eq!(bag_sets(&free), bag_sets(&bounded), "{budget:?}");
    }
}
