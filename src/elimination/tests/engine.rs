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
            order: order.into(),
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
            order: order.into(),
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
                order: Order::MinDegree.into(),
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
            order: Order::MinDegree.into(),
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
            order: Order::MinDegree.into(),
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

        fn make_spec<'a>(order: EngineOrder<'a>, seed: u64) -> RunSpec<'a> {
            RunSpec {
                order,
                seed,
                sample_band: 0,
                update_order_ties: false,
                stop: ElimStop::default(),
                complete_on_deadline: false,
                setup_deadline: None,
            }
        }

        let _meter = crate::meter::arm(std::time::Instant::now());

        // 1. A non-promoting order first must leave `promoted` unpopulated and
        // match a fresh unpromoted residual on both output and meter units.
        let first_spec = make_spec(
            Order::MinDegreeSampled {
                weights: &tie_weights,
            }
            .into(),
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
            Some(prebuilt.active_vertices()),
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
        let fill_order = Order::MinFillSampled {
            weights: &tie_weights,
        };
        let fill_spec = make_spec(fill_order.into(), 1);
        let OrderRun::Completed(first_fill_td) = run_order_prebuilt(&mut prebuilt, fill_spec)
        else {
            panic!("unbounded run must complete");
        };
        assert!(prebuilt.has_promoted());
        assert_eq!(prebuilt.residual().bitset_words, 0);
        let fresh_fill_td = run_order(n, graph.edges(), fill_order, fill_spec.seed);
        assert_eq!(
            first_fill_td, fresh_fill_td,
            "first MinFillSampled TD (n={n})"
        );

        // 3. Interleave promoting and non-promoting orders on the same Prebuilt
        // and verify exact TD equality and exact meter parity (including the
        // refill charge computed from `residual`, not `promoted`).
        let interleaved: [(&str, EngineOrder<'_>, u64); 14] = [
            (
                "MinDegreeSampled-after-bitset",
                Order::MinDegreeSampled {
                    weights: &tie_weights,
                }
                .into(),
                2,
            ),
            (
                "FillDegreeSampled",
                Order::FillDegreeSampled {
                    weights: &tie_weights,
                    degree_coefficient: 1,
                }
                .into(),
                3,
            ),
            ("RelativeFill", Order::RelativeFill.into(), 4),
            (
                "RelativeFillSampled",
                EngineOrder::RelativeFillSampled {
                    weights: &tie_weights,
                },
                15,
            ),
            (
                "MinFillSampled-second",
                Order::MinFillSampled {
                    weights: &tie_weights,
                }
                .into(),
                5,
            ),
            ("MinDegree", Order::MinDegree.into(), 6),
            ("MinFill", Order::MinFill.into(), 7),
            (
                "MinFillRanked",
                Order::MinFillRanked { ranks: &ranks }.into(),
                8,
            ),
            (
                "MinFillWeighted",
                Order::MinFillWeighted {
                    ranks: &ranks,
                    weights: &vertex_weights,
                }
                .into(),
                9,
            ),
            ("NestedDissection", Order::NestedDissection.into(), 10),
            (
                "MinimalTriangulation",
                Order::MinimalTriangulation.into(),
                12,
            ),
            ("MaximumCardinality", Order::MaximumCardinality.into(), 13),
            ("Ranked", Order::Ranked { ranks: &ranks }.into(), 14),
            (
                "MinFillSampled-repeat-seed-1",
                Order::MinFillSampled {
                    weights: &tie_weights,
                }
                .into(),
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
                Some(prebuilt.active_vertices()),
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
        let rel_spec = make_spec(Order::RelativeFill.into(), 21);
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
            Some(promoting_first.active_vertices()),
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

        // And check a fresh Prebuilt whose first run is RelativeFillSampled:
        // it must populate `promoted` and match a fresh graph on both TD and
        // meter units across first and second runs.
        let mut rel_sampled_first = prebuild(&graph, None);
        let rel_sampled_spec = make_spec(
            EngineOrder::RelativeFillSampled {
                weights: &tie_weights,
            },
            22,
        );
        let OrderRun::Completed(td_first) =
            run_order_prebuilt(&mut rel_sampled_first, rel_sampled_spec)
        else {
            panic!("first-run RelativeFillSampled must complete");
        };
        assert!(rel_sampled_first.has_promoted());
        assert_eq!(rel_sampled_first.residual().bitset_words, 0);

        let OrderRun::Completed(ref_td_first) = run_order_on_residual(
            &mut rel_sampled_first.residual().clone(),
            rel_sampled_first.prefix(),
            rel_sampled_first.components(),
            rel_sampled_first.initial_fill(),
            Some(rel_sampled_first.active_vertices()),
            rel_sampled_spec,
            &mut RunScratch::new(),
        ) else {
            panic!("RelativeFillSampled reference must complete");
        };
        assert_eq!(
            td_first, ref_td_first,
            "first-run RelativeFillSampled TD mismatch (n={n})"
        );
        // Verify a second run reusing both `promoted` and `initial_fill`
        // matches a fresh graph on both TD and meter units (+ refill charge).
        let rel_sampled_second = make_spec(
            EngineOrder::RelativeFillSampled {
                weights: &tie_weights,
            },
            23,
        );
        let start = crate::meter::units_spent();
        let OrderRun::Completed(td_second) =
            run_order_prebuilt(&mut rel_sampled_first, rel_sampled_second)
        else {
            panic!("second-run RelativeFillSampled must complete");
        };
        let second_units = crate::meter::units_spent() - start;

        let ref_start = crate::meter::units_spent();
        let OrderRun::Completed(ref_td_second) = run_order_on_residual(
            &mut rel_sampled_first.residual().clone(),
            rel_sampled_first.prefix(),
            rel_sampled_first.components(),
            rel_sampled_first.initial_fill(),
            Some(rel_sampled_first.active_vertices()),
            rel_sampled_second,
            &mut RunScratch::new(),
        ) else {
            panic!("second-run RelativeFillSampled reference must complete");
        };
        let ref_units_second = crate::meter::units_spent() - ref_start;
        assert_eq!(
            td_second, ref_td_second,
            "second-run RelativeFillSampled TD mismatch (n={n})"
        );
        assert_eq!(
            second_units,
            ref_units_second + refill_charge,
            "second-run RelativeFillSampled meter mismatch (n={n})"
        );
    }
}

#[test]
fn sampled_relative_fill_validates_sparse_dense_disconnected_and_reuses_fill_cache() {
    let sparse = chorded_ring(120);
    // Dense bipartite + extra chords to trigger bitset promotion in the residual.
    let mut dense_edges = Vec::new();
    for u in 0..36u32 {
        for v in (u + 1)..36u32 {
            if (u + v) % 3 != 0 {
                dense_edges.push((u, v));
            }
        }
    }
    let dense = crate::Graph::new(36, dense_edges);
    let disconnected = disjoint_grids(6);

    for (label, graph) in [
        ("sparse", &sparse),
        ("dense", &dense),
        ("disconnected", &disconnected),
    ] {
        let n = graph.num_vertices() as usize;
        let weights: Vec<u32> = (0..n).map(|i| 1 + (i as u32 % 5)).collect();
        let mut prebuilt = prebuild(graph, None);
        assert!(
            prebuilt.initial_fill().is_none(),
            "{label}: cache starts empty"
        );

        let run_once = |prebuilt: &mut Prebuilt, seed: u64, band: u64| {
            run_order_prebuilt(
                prebuilt,
                RunSpec {
                    order: EngineOrder::RelativeFillSampled { weights: &weights },
                    seed,
                    sample_band: band,
                    update_order_ties: false,
                    stop: ElimStop::default(),
                    complete_on_deadline: false,
                    setup_deadline: None,
                },
            )
        };

        let OrderRun::Completed(first) = run_once(&mut prebuilt, 17, 0) else {
            panic!("{label}: unbounded sampled relative-fill must complete");
        };
        first.validate(graph).unwrap();
        assert!(
            prebuilt.initial_fill().is_some(),
            "{label}: sampled relative-fill populates the shared initial-fill cache"
        );
        let cached_ptr = prebuilt.initial_fill().unwrap().as_ptr();

        let OrderRun::Completed(second) = run_once(&mut prebuilt, 29, 3) else {
            panic!("{label}: banded sampled relative-fill must complete");
        };
        second.validate(graph).unwrap();
        assert_eq!(
            prebuilt.initial_fill().unwrap().as_ptr(),
            cached_ptr,
            "{label}: subsequent runs reuse the cached initial-fill buffer"
        );

        // Width bound prunes cleanly.
        let pruned = run_order_prebuilt(
            &mut prebuilt,
            RunSpec {
                order: EngineOrder::RelativeFillSampled { weights: &weights },
                seed: 17,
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
        assert!(
            matches!(pruned, OrderRun::WidthAborted),
            "{label}: width bound 0 must abort"
        );

        // Metered repeatability: identical answer and identical work units.
        let epoch = std::time::Instant::now();
        let (a, units_a) = {
            let _meter = crate::meter::arm(epoch);
            let start = crate::meter::units_spent();
            let mut pb = prebuild(graph, None);
            let OrderRun::Completed(td) = run_once(&mut pb, 41, 3) else {
                panic!("{label}: metered run must complete");
            };
            (td, crate::meter::units_spent() - start)
        };
        let (b, units_b) = {
            let _meter = crate::meter::arm(epoch);
            let start = crate::meter::units_spent();
            let mut pb = prebuild(graph, None);
            let OrderRun::Completed(td) = run_once(&mut pb, 41, 3) else {
                panic!("{label}: metered repeat must complete");
            };
            (td, crate::meter::units_spent() - start)
        };
        assert_eq!(a, b, "{label}: metered repeats must match");
        assert_eq!(units_a, units_b, "{label}: metered units must match");
    }

    // Immediate deadline completion still produces a valid decomposition.
    let graph = chorded_ring(200);
    let weights = vec![1u32; graph.num_vertices() as usize];
    let mut prebuilt = prebuild(&graph, None);
    let epoch = std::time::Instant::now();
    let _meter = crate::meter::arm(epoch);
    let run = run_order_prebuilt(
        &mut prebuilt,
        RunSpec {
            order: EngineOrder::RelativeFillSampled { weights: &weights },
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
    let OrderRun::CompletedAtDeadline(_, td) = run else {
        panic!("immediate deadline completion must return a decomposition");
    };
    td.validate(&graph).unwrap();
}

#[test]
fn prebuilt_promoted_is_not_populated_on_multi_component_or_setup_abort() {
    // Two disjoint K_{7,7} components plus 400 isolated vertices:
    // n = 428, m = 98 -> 128*98 <= 428^2 (from_edges stays sparse), while after
    // preprocessing removes the 400 islets, num_active = 28 and 128*98 > 428*28
    // (residual.should_promote_bitset() is true, components.len() == 2).
    let mut multi_edges = Vec::new();
    for comp in 0..2u32 {
        let base = comp * 14;
        for u in 0..7u32 {
            for v in 7..14u32 {
                multi_edges.push((base + u, base + v));
            }
        }
    }
    let multi_graph = crate::Graph::new(428, multi_edges);
    let mut multi = prebuild(&multi_graph, None);
    assert_eq!(multi.components().len(), 2);
    assert_eq!(multi.residual().bitset_words, 0);
    assert!(multi.residual().should_promote_bitset());

    let OrderRun::Completed(td) = run_order_prebuilt(
        &mut multi,
        RunSpec {
            order: Order::MinFill.into(),
            seed: 3,
            sample_band: 0,
            update_order_ties: false,
            stop: ElimStop::default(),
            complete_on_deadline: true,
            setup_deadline: None,
        },
    ) else {
        panic!("unbounded multi-component MinFill must complete");
    };
    td.validate(&multi_graph).unwrap();
    assert!(
        !multi.has_promoted(),
        "multi-component path solves component subgraphs and must not populate whole-residual promoted cache"
    );
    assert_eq!(multi.residual().bitset_words, 0);

    // Single dense residual (K_{10,10} + 400 islets): sparse initially,
    // promotable after preprocessing. An expired setup_deadline aborts inside
    // initial_fill before `promoted` or `initial_fill` is cached; a subsequent
    // unbounded run then populates both cleanly.
    let mut single_edges = Vec::new();
    for u in 0..10u32 {
        for v in 10..20u32 {
            single_edges.push((u, v));
        }
    }
    let single_graph = crate::Graph::new(420, single_edges);
    let weights = vec![1u32; 420];
    let mut single = prebuild(&single_graph, None);
    assert_eq!(single.components().len(), 1);
    assert_eq!(single.residual().bitset_words, 0);
    assert!(single.residual().should_promote_bitset());

    let epoch = std::time::Instant::now();
    let _meter = crate::meter::arm(epoch);
    let aborted = run_order_prebuilt(
        &mut single,
        RunSpec {
            order: Order::MinFillSampled { weights: &weights }.into(),
            seed: 5,
            sample_band: 0,
            update_order_ties: false,
            stop: ElimStop {
                soft_deadline: None,
                hard_deadline: Some(epoch),
                width_bound: None,
            },
            complete_on_deadline: false,
            setup_deadline: Some(epoch),
        },
    );
    assert!(matches!(aborted, OrderRun::DeadlineAborted(Cutoff::Hard)));
    assert!(single.initial_fill().is_none());
    assert!(!single.has_promoted());
    drop(_meter);

    let OrderRun::Completed(td_single) = run_order_prebuilt(
        &mut single,
        RunSpec {
            order: Order::MinFillSampled { weights: &weights }.into(),
            seed: 5,
            sample_band: 0,
            update_order_ties: false,
            stop: ElimStop::default(),
            complete_on_deadline: true,
            setup_deadline: None,
        },
    ) else {
        panic!("unbounded recovery run must complete");
    };
    td_single.validate(&single_graph).unwrap();
    assert!(single.initial_fill().is_some());
    assert!(single.has_promoted());
}

#[test]
fn prebuilt_residual_graph_and_prefix_steps_match_in_sparse_and_bitset_modes() {
    // Core K_{4,4} on 0..8 (irreducible), plus twig 8--0, islet 9, and series
    // vertex 10 attached to non-adjacent 0 and 1 (adds fill edge (0, 1)).
    let mut base_edges = Vec::new();
    for u in 0..4u32 {
        for v in 4..8u32 {
            base_edges.push((u, v));
        }
    }
    base_edges.push((0, 8));
    base_edges.push((0, 10));
    base_edges.push((1, 10));

    // Sparse mode: 200 extra isolated vertices keep 128*m <= n^2.
    let sparse_graph = crate::Graph::new(211, base_edges.clone());
    let sparse = prebuild(&sparse_graph, None);
    assert_eq!(sparse.residual().bitset_words, 0);
    assert_eq!(sparse.num_active(), 8);
    assert_eq!(sparse.num_residual_edges(), 17);
    assert_eq!(sparse.active_vertices(), &[0, 1, 2, 3, 4, 5, 6, 7]);
    let sparse_residual = sparse.residual_graph();
    assert_eq!(sparse_residual.num_vertices(), 8);
    assert_eq!(sparse_residual.edges().len(), 17);
    assert!(sparse_residual.edges().contains(&(0, 1)));

    let sparse_steps: Vec<(u32, Vec<u32>)> = sparse
        .prefix_steps()
        .map(|(v, bag)| (v, bag.to_vec()))
        .collect();
    assert_eq!(sparse_steps.len(), 203);
    assert_eq!(sparse.prefix_steps().rev().count(), 203);
    for (v, bag) in &sparse_steps {
        assert!(bag.windows(2).all(|w| w[0] < w[1]), "bag must be sorted");
        assert!(bag.contains(v));
        assert!(!sparse.active_vertices().contains(v));
    }
    assert!(sparse_steps.contains(&(8, vec![0, 8])));
    assert!(sparse_steps.contains(&(9, vec![9])));
    assert!(sparse_steps.contains(&(10, vec![0, 1, 10])));

    // Bitset mode: n = 11, m = 19 -> 128*19 > 11^2 builds directly in bitset mode.
    let dense_graph = crate::Graph::new(11, base_edges);
    let dense = prebuild(&dense_graph, None);
    assert!(dense.residual().bitset_words > 0);
    assert_eq!(dense.active_vertices(), &[0, 1, 2, 3, 4, 5, 6, 7]);
    assert_eq!(dense.residual_graph(), sparse_residual);

    let dense_steps: Vec<(u32, Vec<u32>)> = dense
        .prefix_steps()
        .map(|(v, bag)| (v, bag.to_vec()))
        .collect();
    assert_eq!(dense_steps.len(), 3);
    assert!(dense_steps.contains(&(8, vec![0, 8])));
    assert!(dense_steps.contains(&(9, vec![9])));
    assert!(dense_steps.contains(&(10, vec![0, 1, 10])));
}
