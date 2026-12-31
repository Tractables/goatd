//! Test-side entry point into the search shell.
//!
//! These tests drive single `(order, seed)` pairs straight from raw edges.
//! Production never does — it always goes through `prebuild` +
//! `run_order_prebuilt`, which amortize graph construction and preprocessing
//! across a whole portfolio — so the raw-edges entry point lives here, next to
//! the module's private internals it needs.

use crate::elimination::Order;
use crate::elimination::engine::*;
use crate::elimination::execution::{Cutoff, ElimStop};
use crate::elimination::graph::EliminationGraph;
use crate::elimination::preprocess::preprocess;

fn complete_bipartite(side: u32) -> crate::Graph {
    let mut edges = Vec::new();
    for left in 0..side {
        for right in side..(2 * side) {
            edges.push((left, right));
        }
    }
    crate::Graph::new(2 * side, edges)
}

fn disjoint_complete_bipartite(side: u32) -> crate::Graph {
    let component_size = 2 * side;
    let mut edges = Vec::new();
    for offset in [0, component_size] {
        for left in offset..(offset + side) {
            for right in (offset + side)..(offset + component_size) {
                edges.push((left, right));
            }
        }
    }
    crate::Graph::new(2 * component_size, edges)
}

/// Two square grids with nothing between them. A grid has no simplicial
/// vertex, so preprocessing leaves both components for the elimination.
fn disjoint_grids(side: u32) -> crate::Graph {
    let component_size = side * side;
    let mut edges = Vec::new();
    for offset in [0, component_size] {
        for row in 0..side {
            for column in 0..side {
                let vertex = offset + row * side + column;
                if column + 1 < side {
                    edges.push((vertex, vertex + 1));
                }
                if row + 1 < side {
                    edges.push((vertex, vertex + side));
                }
            }
        }
    }
    crate::Graph::new(2 * component_size, edges)
}

/// A chorded ring: degree six at every vertex and no simplicial one, so
/// preprocessing hands the whole graph on to the elimination.
fn chorded_ring(vertices: u32) -> crate::Graph {
    let mut edges = Vec::with_capacity(3 * vertices as usize);
    for vertex in 0..vertices {
        edges.push((vertex, (vertex + 1) % vertices));
        edges.push((vertex, (vertex + 7) % vertices));
        edges.push((vertex, (vertex + 53) % vertices));
    }
    crate::Graph::new(vertices, edges)
}

fn complete_at_immediate_deadline(
    graph: &crate::Graph,
    order: Order<'_>,
) -> crate::TreeDecomposition {
    let mut prebuilt = prebuild(graph, None);
    let epoch = std::time::Instant::now();
    let _meter = crate::meter::arm(epoch);
    let run = run_order_prebuilt(
        &mut prebuilt,
        RunSpec {
            order,
            seed: 0,
            sample_band: 0,
            update_order_ties: false,
            stop: ElimStop {
                soft_deadline: None,
                hard_deadline: Some(epoch),
                width_bound: None,
            },
            complete_on_deadline: true,
            setup_deadline: None,
        },
    );
    let OrderRun::CompletedAtDeadline(_, decomposition) = run else {
        panic!("deadline completion must return its completed decomposition");
    };
    decomposition
}

/// Run a single `(order, seed)` pair from raw edges. Builds the graph and
/// runs preprocessing.
pub(super) fn run_order(
    num_vertices: u32,
    edges: &[(u32, u32)],
    order: Order<'_>,
    seed: u64,
) -> crate::TreeDecomposition {
    let graph = EliminationGraph::from_edges(num_vertices, edges);
    let mut reduced = preprocess(graph, None);
    let components = find_connected_components(&reduced.graph);
    match run_order_on_residual(
        &mut reduced.graph,
        &reduced.prefix,
        &components,
        None,
        None,
        RunSpec {
            order,
            seed,
            sample_band: 0,
            update_order_ties: false,
            stop: ElimStop::default(),
            complete_on_deadline: false,
            setup_deadline: None,
        },
        &mut RunScratch::new(),
    ) {
        OrderRun::Completed(decomposition) => decomposition,
        OrderRun::CompletedAtDeadline(..)
        | OrderRun::DeadlineAborted(_)
        | OrderRun::WidthAborted => {
            unreachable!("an unbounded run has no cutoff")
        }
    }
}

#[test]
fn partial_eliminations_are_never_returned_as_decompositions() {
    let graph = complete_bipartite(40);
    let mut prebuilt = prebuild(&graph, None);
    let epoch = std::time::Instant::now();
    let _meter = crate::meter::arm(epoch);

    let mut at_deadline = |complete_on_deadline| {
        run_order_prebuilt(
            &mut prebuilt,
            RunSpec {
                order: Order::MinDegree,
                seed: 0,
                sample_band: 0,
                update_order_ties: false,
                stop: ElimStop {
                    soft_deadline: None,
                    hard_deadline: Some(epoch),
                    width_bound: None,
                },
                complete_on_deadline,
                setup_deadline: None,
            },
        )
    };

    assert!(matches!(
        at_deadline(false),
        OrderRun::DeadlineAborted(Cutoff::Hard)
    ));
    let OrderRun::CompletedAtDeadline(Cutoff::Hard, decomposition) = at_deadline(true) else {
        panic!("deadline completion must return its completed decomposition");
    };
    decomposition.validate(&graph).unwrap();

    let width_limited = run_order_prebuilt(
        &mut prebuilt,
        RunSpec {
            order: Order::MinDegree,
            seed: 0,
            sample_band: 0,
            update_order_ties: false,
            stop: ElimStop {
                soft_deadline: None,
                hard_deadline: None,
                width_bound: Some(0),
            },
            complete_on_deadline: false,
            setup_deadline: None,
        },
    );
    assert!(matches!(width_limited, OrderRun::WidthAborted));
}

#[test]
fn deadline_completion_does_not_emit_one_bag_per_residual_vertex() {
    let graph = complete_bipartite(40);
    let decomposition = complete_at_immediate_deadline(&graph, Order::MinDegree);

    decomposition.validate(&graph).unwrap();
    assert!(decomposition.bags().len() < graph.num_vertices() as usize);
}

#[test]
fn a_soft_cutoff_leaves_the_components_after_it_their_own_orders() {
    // The first grid is well above CHEAP_MODE_MAX_ACTIVE when the soft cutoff
    // is checked, so it stops there with most of itself in one bag. The second
    // grid still has the whole hard deadline, and the vertices from 900 up are
    // exactly that second grid.
    let graph = disjoint_grids(30);
    let mut prebuilt = prebuild(&graph, None);
    let epoch = std::time::Instant::now();
    let _meter = crate::meter::arm(epoch);
    let run = run_order_prebuilt(
        &mut prebuilt,
        RunSpec {
            order: Order::MinDegree,
            seed: 0,
            sample_band: 0,
            update_order_ties: false,
            stop: ElimStop {
                soft_deadline: Some(epoch),
                hard_deadline: Some(epoch + std::time::Duration::from_secs(30)),
                width_bound: None,
            },
            complete_on_deadline: true,
            setup_deadline: None,
        },
    );
    let OrderRun::CompletedAtDeadline(Cutoff::Soft, decomposition) = run else {
        panic!("the soft cutoff completes the residual and reports itself");
    };
    decomposition.validate(&graph).unwrap();

    let widest_second_component = decomposition
        .bags()
        .iter()
        .map(|bag| bag.vertices().iter().filter(|&&v| v >= 900).count())
        .max()
        .expect("a decomposition has bags");
    // Preprocessing takes the four corners of each grid, so the second
    // component reaches the elimination as 896 vertices and is that one bag
    // when it is bagged whole. Decomposed, its bags are around 30.
    assert!(
        widest_second_component < 100,
        "the second grid is decomposed rather than bagged whole, \
         but one bag holds {widest_second_component} of its vertices"
    );
}

#[test]
fn deadline_completion_keeps_unfinished_components_in_separate_bags() {
    let graph = disjoint_complete_bipartite(40);
    let decomposition = complete_at_immediate_deadline(&graph, Order::MinDegree);

    decomposition.validate(&graph).unwrap();
    assert!(decomposition.bags().len() < graph.num_vertices() as usize);
    assert_eq!(decomposition.bags().last().unwrap().vertices().len(), 80);
}

#[test]
fn a_sampled_order_stopped_after_an_elimination_still_bags_that_vertex() {
    // Sampled min-fill removes a vertex, then repairs the fill scores of its
    // neighbours, and reads the deadline while it does. A run stopped there has
    // already taken the vertex out of the graph, so the engine's residual bag
    // does not cover it and the bag it was about to record is the only place it
    // would appear.
    let graph = chorded_ring(2_000);
    let weights = vec![1u32; graph.num_vertices() as usize];
    let decomposition =
        complete_at_immediate_deadline(&graph, Order::MinFillSampled { weights: &weights });

    decomposition.validate(&graph).unwrap();
}

/// Dense non-clique core with a long degree-1 tail so the full input starts in
/// sparse mode and preprocessing peels the tail to a residual that crosses the
/// bitset promotion threshold.
fn sparse_to_dense_core_graph(core: u32, n: u32) -> crate::Graph {
    let mut edges = Vec::new();
    for u in 0..core {
        for v in (u + 1)..core {
            if (u * 7 + v * 13) % 4 != 0 {
                edges.push((u, v));
            }
        }
    }
    for v in core..(n - 1) {
        edges.push((v, v + 1));
    }
    edges.push((0, core));
    crate::Graph::new(n, edges)
}

#[test]
fn prebuilt_promoted_cache_matches_fresh_output_and_meter() {
    for (core, n) in [(80u32, 1_000u32), (200u32, 17_000u32)] {
        let graph = sparse_to_dense_core_graph(core, n);
        let mut prebuilt = prebuild(&graph, None);
        assert_eq!(prebuilt.components().len(), 1);
        assert_eq!(
            prebuilt.residual().bitset_words,
            0,
            "residual should stay sparse for non-promoting orders (n={n})"
        );
        assert!(
            prebuilt.residual().should_promote_bitset(),
            "preprocessed residual should trigger bitset promotion (n={n})"
        );
        assert!(!prebuilt.has_promoted());

        let tie_weights: Vec<u32> = (0..n).map(|v| (v.wrapping_mul(17) % 11) + 1).collect();
        let ranks: Vec<u32> = (0..n).rev().collect();
        let vertex_weights: Vec<u64> = (0..n).map(|v| u64::from(v % 5) + 1).collect();
        let refill_charge = (2 * prebuilt.residual().len() as u64)
            .saturating_add(2 * prebuilt.residual().num_edges as u64)
            .saturating_add(prebuilt.residual().bitset.len() as u64 / 2);

        let make_spec = |order, seed| RunSpec {
            order,
            seed,
            sample_band: 0,
            update_order_ties: false,
            stop: ElimStop::default(),
            complete_on_deadline: false,
            setup_deadline: None,
        };

        let _meter = crate::meter::arm(std::time::Instant::now());

        // 1. A non-promoting order first must leave `promoted` unpopulated and
        // match a fresh unpromoted residual on both output and meter units.
        let first_spec = make_spec(
            Order::MinDegreeSampled {
                weights: &tie_weights,
            },
            11,
        );
        let start = crate::meter::units_spent();
        let OrderRun::Completed(first_td) = run_order_prebuilt(&mut prebuilt, first_spec) else {
            panic!("unbounded run must complete");
        };
        let first_units = crate::meter::units_spent() - start;
        assert!(!prebuilt.has_promoted());

        let ref_start = crate::meter::units_spent();
        let OrderRun::Completed(first_ref_td) = run_order_on_residual(
            &mut prebuilt.residual().clone(),
            prebuilt.prefix(),
            prebuilt.components(),
            None,
            Some(prebuilt.active()),
            first_spec,
            &mut RunScratch::new(),
        ) else {
            panic!("unbounded reference run must complete");
        };
        let first_ref_units = crate::meter::units_spent() - ref_start;
        assert_eq!(first_td, first_ref_td, "first MinDegreeSampled TD (n={n})");
        assert_eq!(
            first_units, first_ref_units,
            "first MinDegreeSampled meter (n={n})"
        );

        // 2. First promoting order populates both `initial_fill` and `promoted`
        // while keeping `residual` sparse.
        let fill_spec = make_spec(
            Order::MinFillSampled {
                weights: &tie_weights,
            },
            1,
        );
        let OrderRun::Completed(first_fill_td) = run_order_prebuilt(&mut prebuilt, fill_spec)
        else {
            panic!("unbounded run must complete");
        };
        assert!(prebuilt.has_promoted());
        assert_eq!(prebuilt.residual().bitset_words, 0);
        let fresh_fill_td = run_order(n, graph.edges(), fill_spec.order, fill_spec.seed);
        assert_eq!(
            first_fill_td, fresh_fill_td,
            "first MinFillSampled TD (n={n})"
        );

        // 3. Interleave promoting and non-promoting orders on the same Prebuilt
        // and verify exact TD equality and exact meter parity (including the
        // refill charge computed from `residual`, not `promoted`).
        let interleaved: [(&str, Order<'_>, u64); 13] = [
            (
                "MinDegreeSampled-after-bitset",
                Order::MinDegreeSampled {
                    weights: &tie_weights,
                },
                2,
            ),
            (
                "FillDegreeSampled",
                Order::FillDegreeSampled {
                    weights: &tie_weights,
                    degree_coefficient: 1,
                },
                3,
            ),
            ("RelativeFill", Order::RelativeFill, 4),
            (
                "MinFillSampled-second",
                Order::MinFillSampled {
                    weights: &tie_weights,
                },
                5,
            ),
            ("MinDegree", Order::MinDegree, 6),
            ("MinFill", Order::MinFill, 7),
            ("MinFillRanked", Order::MinFillRanked { ranks: &ranks }, 8),
            (
                "MinFillWeighted",
                Order::MinFillWeighted {
                    ranks: &ranks,
                    weights: &vertex_weights,
                },
                9,
            ),
            ("NestedDissection", Order::NestedDissection, 10),
            ("MinimalTriangulation", Order::MinimalTriangulation, 12),
            ("MaximumCardinality", Order::MaximumCardinality, 13),
            ("Ranked", Order::Ranked { ranks: &ranks }, 14),
            (
                "MinFillSampled-repeat-seed-1",
                Order::MinFillSampled {
                    weights: &tie_weights,
                },
                1,
            ),
        ];

        for (label, order, seed) in interleaved {
            let spec = make_spec(order, seed);
            let start = crate::meter::units_spent();
            let OrderRun::Completed(td) = run_order_prebuilt(&mut prebuilt, spec) else {
                panic!("{label} must complete");
            };
            let actual_units = crate::meter::units_spent() - start;

            let ref_start = crate::meter::units_spent();
            let OrderRun::Completed(ref_td) = run_order_on_residual(
                &mut prebuilt.residual().clone(),
                prebuilt.prefix(),
                prebuilt.components(),
                prebuilt.initial_fill(),
                Some(prebuilt.active()),
                spec,
                &mut RunScratch::new(),
            ) else {
                panic!("{label} reference must complete");
            };
            let ref_units = crate::meter::units_spent() - ref_start;

            assert_eq!(td, ref_td, "{label} TD mismatch (n={n})");
            assert_eq!(
                actual_units,
                ref_units + refill_charge,
                "{label} meter mismatch (n={n})"
            );
            assert_eq!(
                prebuilt.residual().bitset_words,
                0,
                "{label} must leave residual sparse (n={n})"
            );
        }

        // Also check a fresh Prebuilt whose very first run is a promoting order
        // (`prebuilt.work` starts as `None`, so refill charge is 0).
        let mut promoting_first = prebuild(&graph, None);
        let rel_spec = make_spec(Order::RelativeFill, 21);
        let start = crate::meter::units_spent();
        let OrderRun::Completed(td) = run_order_prebuilt(&mut promoting_first, rel_spec) else {
            panic!("RelativeFill must complete");
        };
        let actual_units = crate::meter::units_spent() - start;
        assert!(promoting_first.has_promoted());
        assert_eq!(promoting_first.residual().bitset_words, 0);

        let ref_start = crate::meter::units_spent();
        let OrderRun::Completed(ref_td) = run_order_on_residual(
            &mut promoting_first.residual().clone(),
            promoting_first.prefix(),
            promoting_first.components(),
            None,
            Some(promoting_first.active()),
            rel_spec,
            &mut RunScratch::new(),
        ) else {
            panic!("RelativeFill reference must complete");
        };
        let ref_units = crate::meter::units_spent() - ref_start;
        assert_eq!(td, ref_td, "first-run RelativeFill TD mismatch (n={n})");
        assert_eq!(
            actual_units, ref_units,
            "first-run RelativeFill meter mismatch (n={n})"
        );
    }
}
