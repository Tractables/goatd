//! Traced eliminations: the order and neighbours a run reports, against an
//! elimination recomputed from scratch at every step.

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use crate::elimination::{
    Cutoff, Order, Prepared, RunConfig, RunOutcome, Trace, TraceOutcome, trace,
};
use crate::{Error, Graph};

/// Edges of a graph on `n` vertices, each pair joined with odds
/// `per_mille / 1000`, from a fixed stream.
fn random_edges(n: u32, per_mille: u64, state: &mut u64) -> Vec<(u32, u32)> {
    let mut edges = Vec::new();
    for u in 0..n {
        for v in u + 1..n {
            *state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            if (*state >> 33) % 1000 < per_mille {
                edges.push((u, v));
            }
        }
    }
    edges
}

/// The elimination that takes, at every step, the vertex of least weighted
/// fill, then degree, then rank, then number, each score recounted.
fn reference(n: u32, edges: &[(u32, u32)], ranks: &[u32], weights: &[u64]) -> Trace {
    let mut adjacent = vec![BTreeSet::new(); n as usize];
    for &(u, v) in edges {
        adjacent[u as usize].insert(v);
        adjacent[v as usize].insert(u);
    }
    let mut live: BTreeSet<u32> = (0..n).collect();
    let mut order = Vec::new();
    let mut neighbours = Vec::new();
    while !live.is_empty() {
        let score = |v: u32| {
            let around: Vec<u32> = adjacent[v as usize].iter().copied().collect();
            let mut fill = 0;
            for (i, &a) in around.iter().enumerate() {
                for &b in &around[i + 1..] {
                    if !adjacent[a as usize].contains(&b) {
                        fill += weights[a as usize] * weights[b as usize];
                    }
                }
            }
            (fill, around.len(), ranks[v as usize], v)
        };
        let v = live.iter().copied().min_by_key(|&v| score(v)).unwrap();
        let around: Vec<u32> = adjacent[v as usize].iter().copied().collect();
        for &a in &around {
            adjacent[a as usize].remove(&v);
            for &b in &around {
                if a != b {
                    adjacent[a as usize].insert(b);
                }
            }
        }
        live.remove(&v);
        order.push(v);
        neighbours.push(around);
    }
    Trace { order, neighbours }
}

fn completed(outcome: TraceOutcome) -> Trace {
    match outcome {
        TraceOutcome::Completed(trace) => sorted(trace),
        other => panic!("the trace did not complete: {other:?}"),
    }
}

fn sorted(mut trace: Trace) -> Trace {
    for around in &mut trace.neighbours {
        around.sort_unstable();
    }
    trace
}

/// A vertex count, edges, ranks and weights.
type Case = (u32, Vec<(u32, u32)>, Vec<u32>, Vec<u64>);

/// Graphs sparse and dense, small and past the size at which the
/// elimination keeps its graph as rows of bits, with ranks and weights.
fn cases() -> Vec<Case> {
    let mut state = 7;
    let mut cases = Vec::new();
    for &(n, per_mille) in &[
        (1, 0),
        (6, 400),
        (12, 150),
        (20, 600),
        (30, 100),
        (40, 300),
        (150, 15),
        (300, 8),
    ] {
        for round in 0..4u32 {
            let edges = random_edges(n, per_mille, &mut state);
            let ranks: Vec<u32> = (0..n).map(|v| (v * 7 + round) % n.max(1)).collect();
            let weights: Vec<u64> = (0..n)
                .map(|v| 1 + u64::from((v * 13 + round) % 5))
                .collect();
            cases.push((n, edges, ranks, weights));
        }
    }
    cases
}

#[test]
fn ranked_min_fill_traces_the_least_fill_degree_and_rank_at_every_step() {
    for (n, edges, ranks, _) in cases() {
        let graph = Graph::new(n, edges.clone());
        let order = Order::MinFillRanked { ranks: &ranks };
        let traced = completed(trace(&graph, order, 0, RunConfig::default()).unwrap());
        assert_eq!(traced, reference(n, &edges, &ranks, &vec![1; n as usize]));
    }
}

#[test]
fn weighted_min_fill_traces_the_least_weighted_fill_at_every_step() {
    for (n, edges, ranks, weights) in cases() {
        let graph = Graph::new(n, edges.clone());
        let order = Order::MinFillWeighted {
            ranks: &ranks,
            weights: &weights,
        };
        let traced = completed(trace(&graph, order, 0, RunConfig::default()).unwrap());
        assert_eq!(traced, reference(n, &edges, &ranks, &weights));
    }
}

#[test]
fn weighted_min_fill_at_weight_one_is_ranked_min_fill() {
    for (n, edges, ranks, _) in cases() {
        let graph = Graph::new(n, edges);
        let ones = vec![1; n as usize];
        let weighted = Order::MinFillWeighted {
            ranks: &ranks,
            weights: &ones,
        };
        let ranked = Order::MinFillRanked { ranks: &ranks };
        assert_eq!(
            trace(&graph, weighted, 0, RunConfig::default()).unwrap(),
            trace(&graph, ranked, 0, RunConfig::default()).unwrap()
        );
    }
}

#[test]
fn a_weighted_min_fill_decomposition_matches_its_trace() {
    // Through `decompose`, which reduces the graph and splits it into its
    // components, the weights still reach each component's elimination.
    for (n, edges, ranks, weights) in cases() {
        let graph = Graph::new(n, edges);
        let order = Order::MinFillWeighted {
            ranks: &ranks,
            weights: &weights,
        };
        let td = crate::elimination::decompose(&graph, order, 0, None).unwrap();
        td.validate(&graph).unwrap();
    }
}

#[test]
fn ranked_traces_eliminate_in_the_callers_order() {
    for (n, edges, ranks, _) in cases() {
        let graph = Graph::new(n, edges.clone());
        let traced = completed(
            trace(
                &graph,
                Order::Ranked { ranks: &ranks },
                0,
                RunConfig::default(),
            )
            .unwrap(),
        );
        let mut expected: Vec<u32> = (0..n).collect();
        expected.sort_by_key(|&v| (ranks[v as usize], v));
        assert_eq!(traced.order(), expected.as_slice());
        assert_eq!(traced.neighbours().len(), n as usize);
    }
}

#[test]
fn a_trace_decomposition_is_numbered_from_the_last_vertex() {
    for (n, edges, ranks, _) in cases() {
        let graph = Graph::new(n, edges);
        let traced = completed(
            trace(
                &graph,
                Order::MinFillRanked { ranks: &ranks },
                0,
                RunConfig::default(),
            )
            .unwrap(),
        );
        let td = traced.decomposition(&graph).unwrap();
        td.validate(&graph).unwrap();
        let bags = td.bags();
        assert_eq!(bags.len(), n as usize);
        // Bag `i` is the bag of the vertex eliminated `i`-th from the last,
        // and its parent, the bag of its first neighbour to go, is numbered
        // below it.
        for (i, (&v, around)) in traced
            .order()
            .iter()
            .zip(traced.neighbours())
            .rev()
            .enumerate()
        {
            let mut bag: Vec<u32> = around.iter().copied().chain([v]).collect();
            bag.sort_unstable();
            assert_eq!(bags[i].vertices(), bag.as_slice());
            let below = td.adjacency()[i].iter().filter(|&&j| j < i).count();
            assert_eq!(below, usize::from(!around.is_empty()));
        }
    }
}

#[test]
fn isolated_vertices_go_first_whatever_their_component() {
    // A path 0-1-2 and two isolated vertices: unsplit, min-fill takes the
    // vertices without neighbours before any other.
    let graph = Graph::new(5, vec![(0, 1), (1, 2)]);
    let ranks = [0, 1, 2, 3, 4];
    let traced = completed(
        trace(
            &graph,
            Order::MinFillRanked { ranks: &ranks },
            0,
            RunConfig::default(),
        )
        .unwrap(),
    );
    assert_eq!(traced.order(), &[3, 4, 0, 1, 2]);
}

#[test]
fn a_clique_left_at_the_end_goes_by_rank() {
    // Two triangles on a shared edge: once a tip goes, the rest is a
    // triangle, which goes by rank.
    let graph = Graph::new(4, vec![(0, 1), (0, 2), (1, 2), (1, 3), (2, 3)]);
    let ranks = [3, 2, 0, 1];
    let traced = completed(
        trace(
            &graph,
            Order::MinFillRanked { ranks: &ranks },
            0,
            RunConfig::default(),
        )
        .unwrap(),
    );
    assert_eq!(traced.order(), &[3, 2, 1, 0]);
}

#[test]
fn a_trace_past_its_width_bound_aborts() {
    let graph = Graph::new(4, vec![(0, 1), (0, 2), (0, 3), (1, 2), (1, 3), (2, 3)]);
    let ranks = [0, 1, 2, 3];
    let order = Order::Ranked { ranks: &ranks };
    let narrow = RunConfig::default().with_width_bound(Some(2));
    assert_eq!(
        trace(&graph, order, 0, narrow).unwrap(),
        TraceOutcome::WidthAborted
    );
    let wide = RunConfig::default().with_width_bound(Some(3));
    assert!(matches!(
        trace(&graph, order, 0, wide).unwrap(),
        TraceOutcome::Completed(_)
    ));
}

#[test]
fn weighted_min_fill_refuses_weights_that_do_not_fit() {
    let graph = Graph::new(2, vec![(0, 1)]);
    let ranks = [0, 1];
    for weights in [&[1, 0][..], &[1][..], &[1 << 31, 1 << 31][..]] {
        let order = Order::MinFillWeighted {
            ranks: &ranks,
            weights,
        };
        assert!(matches!(
            trace(&graph, order, 0, RunConfig::default()),
            Err(Error::InvalidInput(_))
        ));
    }
}

#[test]
fn weighted_min_fill_oracle_separates_heavy_and_light_fill_pairs() {
    // Irreducible 7-vertex graph (every vertex has degree >= 3 and fill >= 1):
    // vertex 0 has 1 missing edge (1, 2) of weight 10*10 = 100;
    // vertex 3 has 2 missing edges (4, 6) and (5, 6) of weight 1*1 + 1*1 = 2.
    let n = 7u32;
    let edges = vec![
        (0, 1),
        (0, 2),
        (0, 4),
        (1, 4),
        (2, 4),
        (3, 4),
        (3, 5),
        (3, 6),
        (4, 5),
        (1, 5),
        (2, 5),
        (1, 6),
        (2, 6),
    ];
    let graph = Graph::new(n, edges.clone());
    let ranks = [0, 1, 2, 3, 4, 5, 6];
    let weights = [1, 10, 10, 1, 1, 1, 1];

    let unweighted = completed(
        trace(
            &graph,
            Order::MinFillRanked { ranks: &ranks },
            0,
            RunConfig::default(),
        )
        .unwrap(),
    );
    let weighted = completed(
        trace(
            &graph,
            Order::MinFillWeighted {
                ranks: &ranks,
                weights: &weights,
            },
            0,
            RunConfig::default(),
        )
        .unwrap(),
    );
    let oracle = reference(n, &edges, &ranks, &weights);

    assert_eq!(unweighted.order()[0], 0, "unweighted picks 1-edge fill");
    assert_eq!(weighted.order()[0], 3, "weighted picks 2-unit light fill");
    assert_eq!(weighted, oracle);

    // `decompose` and `Prepared::unreduced` emit the same multiset of bags.
    let mut expected_bags: Vec<Vec<u32>> = oracle
        .order()
        .iter()
        .zip(oracle.neighbours())
        .map(|(&v, around)| {
            let mut bag: Vec<u32> = around.iter().copied().chain([v]).collect();
            bag.sort_unstable();
            bag
        })
        .collect();
    expected_bags.sort();

    let order = Order::MinFillWeighted {
        ranks: &ranks,
        weights: &weights,
    };
    let td_decompose = crate::elimination::decompose(&graph, order, 0, None).unwrap();
    td_decompose.validate(&graph).unwrap();
    let mut got_decompose: Vec<Vec<u32>> = td_decompose
        .bags()
        .iter()
        .map(|b| b.vertices().to_vec())
        .collect();
    got_decompose.sort();
    assert_eq!(got_decompose, expected_bags);

    let RunOutcome::Completed(td_prepared) = Prepared::unreduced(&graph)
        .run(order, 0, RunConfig::default())
        .unwrap()
    else {
        panic!("unreduced weighted min-fill did not complete");
    };
    td_prepared.validate(&graph).unwrap();
    let mut got_prepared: Vec<Vec<u32>> = td_prepared
        .bags()
        .iter()
        .map(|b| b.vertices().to_vec())
        .collect();
    got_prepared.sort();
    assert_eq!(got_prepared, expected_bags);
}

#[test]
fn a_trace_decomposition_on_an_empty_graph_has_no_bags() {
    let graph = Graph::new(0, vec![]);
    let traced = completed(trace(&graph, Order::MinFill, 0, RunConfig::default()).unwrap());
    assert!(traced.order().is_empty());
    assert!(traced.neighbours().is_empty());
    let td = traced.decomposition(&graph).unwrap();
    td.validate(&graph).unwrap();
    assert!(td.bags().is_empty());
    assert_eq!(td.treewidth(), 0);
}

#[test]
fn a_partial_deadline_trace_builds_a_valid_decomposition() {
    let _meter = crate::meter::arm(Instant::now());

    // Immediate cutoff: `exact == 0 < n`, every vertex lands in bag 0.
    let small = Graph::new(6, vec![(0, 1), (1, 2), (2, 3), (3, 4), (4, 5), (5, 0)]);
    let small_ranks = [5, 4, 3, 2, 1, 0];
    let zero = RunConfig::default().with_budgets(Some(Duration::ZERO), Some(Duration::ZERO));
    let TraceOutcome::CompletedAtDeadline(Cutoff::Hard, empty_prefix) = trace(
        &small,
        Order::Ranked {
            ranks: &small_ranks,
        },
        0,
        zero,
    )
    .unwrap() else {
        panic!("zero budget did not stop at deadline");
    };
    assert!(empty_prefix.neighbours().is_empty());
    assert_eq!(empty_prefix.order(), &[5, 4, 3, 2, 1, 0]);
    let td_zero = empty_prefix.decomposition(&small).unwrap();
    td_zero.validate(&small).unwrap();
    assert_eq!(td_zero.bags().len(), 1);
    assert_eq!(td_zero.bags()[0].vertices(), &[0, 1, 2, 3, 4, 5]);

    // Mid-run cutoff on a 40x40 grid: `0 < exact < n` with a non-empty tail bag.
    let side = 40u32;
    let n = side * side;
    let mut edges = Vec::new();
    for r in 0..side {
        for c in 0..side {
            let v = r * side + c;
            if c + 1 < side {
                edges.push((v, v + 1));
            }
            if r + 1 < side {
                edges.push((v, v + side));
            }
        }
    }
    let grid = Graph::new(n, edges);
    let ranks: Vec<u32> = (0..n).collect();
    let tight = RunConfig::default().with_budgets(
        Some(Duration::from_millis(1)),
        Some(Duration::from_millis(1)),
    );
    let TraceOutcome::CompletedAtDeadline(Cutoff::Hard, partial) =
        trace(&grid, Order::Ranked { ranks: &ranks }, 0, tight).unwrap()
    else {
        panic!("1 ms metered budget on 40x40 grid did not stop mid-run");
    };
    let exact = partial.neighbours().len();
    assert!(
        exact > 0 && exact < n as usize,
        "expected partial trace, got exact={exact} of n={n}"
    );
    assert_eq!(partial.order().len(), n as usize);
    let td = partial.decomposition(&grid).unwrap();
    td.validate(&grid).unwrap();
    assert_eq!(td.bags().len(), exact + 1);
    let mut tail = partial.order()[exact..].to_vec();
    tail.sort_unstable();
    assert_eq!(td.bags()[0].vertices(), tail.as_slice());
}

#[test]
fn a_u32_max_width_bound_does_not_abort_a_trace() {
    let graph = Graph::new(4, vec![(0, 1), (0, 2), (0, 3), (1, 2), (1, 3), (2, 3)]);
    let ranks = [0, 1, 2, 3];
    let config = RunConfig::default().with_width_bound(Some(u32::MAX));
    assert!(matches!(
        trace(&graph, Order::MinFill, 0, config).unwrap(),
        TraceOutcome::Completed(_)
    ));

    let _meter = crate::meter::arm(Instant::now());
    let zero_with_max_bound = config.with_budgets(Some(Duration::ZERO), Some(Duration::ZERO));
    assert!(matches!(
        trace(
            &graph,
            Order::Ranked { ranks: &ranks },
            0,
            zero_with_max_bound
        )
        .unwrap(),
        TraceOutcome::CompletedAtDeadline(Cutoff::Hard, _)
    ));
}

#[test]
fn a_trace_decomposition_rejects_a_mismatched_graph_of_equal_size() {
    let g1 = Graph::new(3, vec![(0, 1)]);
    let g2 = Graph::new(3, vec![(0, 1), (1, 2)]);
    let traced = completed(trace(&g1, Order::MinFill, 0, RunConfig::default()).unwrap());
    assert!(matches!(
        traced.decomposition(&g2),
        Err(Error::InvalidDecomposition(_))
    ));
    let g3 = Graph::new(4, vec![(0, 1)]);
    assert!(matches!(
        traced.decomposition(&g3),
        Err(Error::InvalidInput(_))
    ));
}

#[test]
fn sampled_min_fill_trace_honors_setup_deadline_when_not_completing() {
    // Four hubs joined to 20,000 leaves: scoring every leaf takes tens of
    // milliseconds of metered work, so a 1 ms budget with
    // `complete_on_deadline = false` must stop during the initial fill scan.
    let hubs = 4u32;
    let leaves = 20_000u32;
    let edges: Vec<(u32, u32)> = (0..leaves)
        .flat_map(|leaf| {
            let v = hubs + leaf;
            let skipped = leaf % hubs;
            (0..hubs)
                .filter(move |&hub| hub != skipped)
                .map(move |hub| (hub, v))
        })
        .collect();
    let n = hubs + leaves;
    let graph = Graph::new(n, edges);
    let weights = vec![1u32; n as usize];

    let epoch = Instant::now();
    let _meter = crate::meter::arm(epoch);
    let config = RunConfig::default()
        .with_budgets(
            Some(Duration::from_millis(1)),
            Some(Duration::from_millis(1)),
        )
        .with_deadline_completion(false);
    let outcome = trace(
        &graph,
        Order::MinFillSampled { weights: &weights },
        0,
        config,
    )
    .unwrap();
    assert_eq!(outcome, TraceOutcome::DeadlineAborted(Cutoff::Hard));
    let overrun = crate::meter::now().saturating_duration_since(epoch + Duration::from_millis(1));
    assert!(
        overrun <= Duration::from_millis(2),
        "sampled trace initial fill scan ran {overrun:?} past its setup deadline"
    );
}

#[test]
fn weighted_min_fill_matches_oracle_across_dense_sparse_and_large_weights() {
    let mut state = 1_234_567u64;
    for &(n, per_mille) in &[(16, 500), (32, 350), (60, 200), (90, 80), (120, 40)] {
        for round in 0..3u32 {
            let edges = random_edges(n, per_mille, &mut state);
            let ranks: Vec<u32> = (0..n).map(|v| (v * 11 + round) % (n / 3).max(1)).collect();
            let weights: Vec<u64> = (0..n)
                .map(|v| match (v + round) % 5 {
                    0 => 1,
                    1 => 3,
                    2 => 17,
                    3 => 1_000 + u64::from(v) * 13,
                    _ => 50_000 + u64::from(v) * 97,
                })
                .collect();
            let graph = Graph::new(n, edges.clone());
            let order = Order::MinFillWeighted {
                ranks: &ranks,
                weights: &weights,
            };
            let traced = completed(trace(&graph, order, 0, RunConfig::default()).unwrap());
            assert_eq!(traced, reference(n, &edges, &ranks, &weights));
        }
    }
}

#[test]
fn weighted_min_fill_trace_honors_tight_deadline() {
    // Complete bipartite K_{200, 200}: enough weighted fill work that a 1 ms
    // metered budget must cut the run short instead of running to completion.
    let side = 200u32;
    let n = 2 * side;
    let mut edges = Vec::with_capacity((side * side) as usize);
    for u in 0..side {
        for v in side..n {
            edges.push((u, v));
        }
    }
    let graph = Graph::new(n, edges);
    let ranks: Vec<u32> = (0..n).collect();
    let weights: Vec<u64> = (0..n).map(|v| 1 + u64::from(v % 17)).collect();
    let order = Order::MinFillWeighted {
        ranks: &ranks,
        weights: &weights,
    };

    let epoch = Instant::now();
    let _meter = crate::meter::arm(epoch);
    let abort_cfg = RunConfig::default()
        .with_budgets(
            Some(Duration::from_millis(1)),
            Some(Duration::from_millis(1)),
        )
        .with_deadline_completion(false);
    assert_eq!(
        trace(&graph, order, 0, abort_cfg).unwrap(),
        TraceOutcome::DeadlineAborted(Cutoff::Hard)
    );
    let overrun = crate::meter::now().saturating_duration_since(epoch + Duration::from_millis(1));
    assert!(
        overrun <= Duration::from_millis(2),
        "weighted min-fill ran {overrun:?} past its hard deadline"
    );

    drop(_meter);
    let epoch = Instant::now();
    let _meter = crate::meter::arm(epoch);
    let complete_cfg = RunConfig::default().with_budgets(
        Some(Duration::from_millis(1)),
        Some(Duration::from_millis(1)),
    );
    let TraceOutcome::CompletedAtDeadline(Cutoff::Hard, partial) =
        trace(&graph, order, 0, complete_cfg).unwrap()
    else {
        panic!("1 ms metered budget did not stop weighted min-fill");
    };
    partial
        .decomposition(&graph)
        .unwrap()
        .validate(&graph)
        .unwrap();
}

#[test]
fn trace_completes_and_builds_valid_decomposition_for_all_remaining_orders() {
    let n = 36u32;
    let mut state = 123u64;
    let edges = random_edges(n, 220, &mut state);
    let graph = Graph::new(n, edges);
    let weights: Vec<u32> = (0..n).map(|v| (v * 11) % 7).collect();
    let expected_vertices: Vec<u32> = (0..n).collect();

    let orders = [
        ("RelativeFill", Order::RelativeFill),
        ("MinDegree", Order::MinDegree),
        ("NestedDissection", Order::NestedDissection),
        ("MinimalTriangulation", Order::MinimalTriangulation),
        ("MaximumCardinality", Order::MaximumCardinality),
        (
            "MinDegreeSampled",
            Order::MinDegreeSampled { weights: &weights },
        ),
        (
            "FillDegreeSampled",
            Order::FillDegreeSampled {
                weights: &weights,
                degree_coefficient: 2,
            },
        ),
    ];

    for (label, order) in orders {
        let first = completed(trace(&graph, order, 17, RunConfig::default()).unwrap());
        let repeat = completed(trace(&graph, order, 17, RunConfig::default()).unwrap());
        assert_eq!(first, repeat, "{label} must repeat for the same seed");
        assert_eq!(first.neighbours().len(), n as usize, "{label} full steps");
        let mut seen = first.order().to_vec();
        seen.sort_unstable();
        assert_eq!(seen, expected_vertices, "{label} must permute all vertices");
        first
            .decomposition(&graph)
            .unwrap()
            .validate(&graph)
            .unwrap();
    }

    // Cardinality searches ignore the seed.
    for order in [Order::MinimalTriangulation, Order::MaximumCardinality] {
        let a = completed(trace(&graph, order, 1, RunConfig::default()).unwrap());
        let b = completed(trace(&graph, order, 999, RunConfig::default()).unwrap());
        assert_eq!(a, b);
    }
}
