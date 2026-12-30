//! What the documentation promises between entry points, on both unbudgeted
//! runs and budgeted runs under the work meter: one seed gives one
//! decomposition, the first of `candidates` is what `decompose` returns, the
//! traced variants return what the untraced ones do, the trace's last best
//! candidate has the returned width, and all four entry points spend the same
//! meter units.

use std::time::{Duration, Instant};

use goatd::Graph;
use goatd::elimination::{Order, decompose};
use goatd::meter;
use goatd::portfolio::{
    self, CandidateOutcome, PortfolioConfig, candidates, candidates_traced, decompose_traced,
};

#[path = "sweep/common.rs"]
mod common;

fn grid(rows: u32, cols: u32) -> Graph {
    let mut edges = Vec::new();
    for r in 0..rows {
        for c in 0..cols {
            let v = r * cols + c;
            if c + 1 < cols {
                edges.push((v, v + 1));
            }
            if r + 1 < rows {
                edges.push((v, v + cols));
            }
        }
    }
    Graph::new(rows * cols, edges)
}

fn bipartite_fixture() -> Graph {
    // A small bipartite graph (6 x 8) with regular-enough degrees so the
    // bipartite lift and closing stages run cleanly inside a short budget.
    let mut edges = Vec::new();
    for u in 0..6u32 {
        for step in 0..4u32 {
            let v = 6 + (u + step) % 8;
            edges.push((u, v));
        }
    }
    Graph::new(14, edges)
}

fn irregular_bipartite_fixture() -> Graph {
    // Subdivided K_5 (vertices 0..5 on one side, 10 degree-2 vertices 5..15 on
    // the other) plus a degree-5 vertex 15 adjacent to 0..5. The drop side has
    // degrees [2 x 10, 5], so the bipartite lift walks two rungs ([u32::MAX, 2])
    // whose lifted widths tie.
    let mut edges = Vec::new();
    let mut next = 5u32;
    for i in 0..5u32 {
        for j in (i + 1)..5u32 {
            edges.push((i, next));
            edges.push((j, next));
            next += 1;
        }
    }
    for i in 0..5u32 {
        edges.push((i, next));
    }
    Graph::new(next + 1, edges)
}

#[test]
fn unbudgeted_runs_agree_across_entry_points() {
    let mut rng = common::Rng(0x5eed_1212_000b);
    for round in 0..120 {
        let graph = common::random_graph(&mut rng, 25);
        let n = graph.num_vertices() as usize;
        let seed = rng.below(1000);
        let weights: Vec<u32> = (0..n).map(|_| rng.below(5) as u32).collect();
        for order in [
            Order::MinFill,
            Order::MinDegree,
            Order::NestedDissection,
            Order::MinFillSampled { weights: &weights },
            Order::MinDegreeSampled { weights: &weights },
        ] {
            let first = decompose(&graph, order, seed, None).unwrap();
            let second = decompose(&graph, order, seed, None).unwrap();
            assert_eq!(
                first, second,
                "round {round} {order:?}: same seed, two answers"
            );
        }

        let ones = vec![1; n];
        let config = PortfolioConfig::standard();
        let best = portfolio::decompose(&graph, &ones, seed, config).unwrap();
        let again = portfolio::decompose(&graph, &ones, seed, config).unwrap();
        assert_eq!(
            best, again,
            "round {round}: portfolio, same seed, two answers"
        );
        let listed = candidates(&graph, &ones, seed, config).unwrap();
        assert_eq!(
            listed[0], best,
            "round {round}: candidates[0] is not decompose"
        );
        let mut traced_best = None;
        let traced = decompose_traced(&graph, &ones, seed, config, &mut |candidate| {
            if let CandidateOutcome::Produced {
                best: true, width, ..
            } = candidate.outcome
            {
                traced_best = Some(width);
            }
        })
        .unwrap();
        assert_eq!(traced, best, "round {round}: decompose_traced differs");
        assert_eq!(
            traced_best,
            Some(best.treewidth()),
            "round {round}: the last best candidate traced is not the returned width"
        );
        let listed_traced = candidates_traced(&graph, &ones, seed, config, &mut |_| {}).unwrap();
        assert_eq!(
            listed_traced.len(),
            listed.len(),
            "round {round}: list lengths"
        );
        for (index, (with_origin, plain)) in listed_traced.iter().zip(&listed).enumerate() {
            assert_eq!(
                &with_origin.decomposition, plain,
                "round {round}: candidates_traced[{index}] differs"
            );
        }
    }
}

#[test]
fn metered_budgeted_runs_agree_across_entry_points() {
    let mut rng = common::Rng(0x5eed_b0d6_e701);
    let cases = [
        ("grid_4x4", grid(4, 4), 10u64),
        ("grid_4x4", grid(4, 4), 50),
        ("bipartite_6x8", bipartite_fixture(), 10),
        ("irregular_bipartite", irregular_bipartite_fixture(), 500),
        ("random_16", common::random_graph(&mut rng, 16), 10),
    ];
    let epoch = Instant::now();

    for (name, graph, ms) in &cases {
        let n = graph.num_vertices() as usize;
        let weights: Vec<u32> = (0..n).map(|i| 1 + (i as u32 % 4)).collect();
        let seed = 17;
        let config = PortfolioConfig::standard_with_budget(Duration::from_millis(*ms));
        let label = format!("{name} {ms}ms");

        let (best, units_best) = {
            let _guard = meter::arm(epoch);
            let start = meter::units_spent();
            let td = portfolio::decompose(graph, &weights, seed, config).unwrap();
            (td, meter::units_spent() - start)
        };
        let (again, units_again) = {
            let _guard = meter::arm(epoch);
            let start = meter::units_spent();
            let td = portfolio::decompose(graph, &weights, seed, config).unwrap();
            (td, meter::units_spent() - start)
        };
        assert_eq!(best, again, "{label}: same seed, two answers");
        assert_eq!(units_best, units_again, "{label}: repeat units differ");

        let (listed, units_listed) = {
            let _guard = meter::arm(epoch);
            let start = meter::units_spent();
            let cands = candidates(graph, &weights, seed, config).unwrap();
            (cands, meter::units_spent() - start)
        };
        assert!(!listed.is_empty(), "{label}: empty candidate list");
        assert_eq!(listed[0], best, "{label}: candidates[0] is not decompose");
        assert_eq!(units_listed, units_best, "{label}: candidates units differ");

        let mut traced_best = None;
        let (traced, units_traced) = {
            let _guard = meter::arm(epoch);
            let start = meter::units_spent();
            let td = decompose_traced(graph, &weights, seed, config, &mut |candidate| {
                if let CandidateOutcome::Produced {
                    best: true, width, ..
                } = candidate.outcome
                {
                    traced_best = Some(width);
                }
            })
            .unwrap();
            (td, meter::units_spent() - start)
        };
        assert_eq!(traced, best, "{label}: decompose_traced differs");
        assert_eq!(
            units_traced, units_best,
            "{label}: decompose_traced units differ"
        );
        assert_eq!(
            traced_best,
            Some(best.treewidth()),
            "{label}: last best candidate in decompose_traced does not match width"
        );

        let mut listed_traced_best = None;
        let (listed_traced, units_listed_traced) = {
            let _guard = meter::arm(epoch);
            let start = meter::units_spent();
            let cands = candidates_traced(graph, &weights, seed, config, &mut |candidate| {
                if let CandidateOutcome::Produced {
                    best: true, width, ..
                } = candidate.outcome
                {
                    listed_traced_best = Some(width);
                }
            })
            .unwrap();
            (cands, meter::units_spent() - start)
        };
        assert_eq!(
            units_listed_traced, units_best,
            "{label}: candidates_traced units differ"
        );
        assert_eq!(
            listed_traced_best,
            Some(best.treewidth()),
            "{label}: last best candidate in candidates_traced does not match width"
        );
        assert_eq!(listed_traced.len(), listed.len(), "{label}: list lengths");
        for (index, (with_origin, plain)) in listed_traced.iter().zip(&listed).enumerate() {
            assert_eq!(
                &with_origin.decomposition, plain,
                "{label}: candidates_traced[{index}] differs"
            );
        }
    }
}

#[test]
fn bipartite_lift_multi_rung_preserves_best_flag() {
    let graph = irregular_bipartite_fixture();
    let weights = vec![1; graph.num_vertices() as usize];
    let config = PortfolioConfig::standard_with_budget(Duration::from_millis(500));
    let epoch = Instant::now();
    let _guard = meter::arm(epoch);

    let mut lift_outcomes = Vec::new();
    let mut last_best = None;
    let td = decompose_traced(&graph, &weights, 17, config, &mut |candidate| {
        if candidate.stage == goatd::portfolio::Stage::BipartiteLift {
            lift_outcomes.push(candidate.outcome);
        }
        if let CandidateOutcome::Produced {
            best: true, width, ..
        } = candidate.outcome
        {
            last_best = Some((candidate.stage, width));
        }
    })
    .unwrap();

    assert_eq!(
        lift_outcomes.len(),
        1,
        "bipartite lift reports once across its rungs: {lift_outcomes:?}"
    );
    assert!(
        matches!(
            lift_outcomes[0],
            CandidateOutcome::Produced { best: true, width, .. } if width == td.treewidth()
        ),
        "winning bipartite lift rung must keep best=true: {lift_outcomes:?}"
    );
    assert_eq!(
        last_best,
        Some((goatd::portfolio::Stage::BipartiteLift, td.treewidth()))
    );
}
