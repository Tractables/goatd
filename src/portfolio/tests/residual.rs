use std::time::{Duration, Instant};

use crate::decomposition::{minimalize_at, vertex_rebuild};
use crate::elimination::{Order, decompose, engine};
use crate::portfolio::candidates::CandidateSet;
use crate::portfolio::trace::{CandidateOrigin, CandidateOutcome, Pass, Stage};
use crate::portfolio::{
    PortfolioConfig, SamplingPatience, TraceSink, candidates_traced, post_reinsert_merge_loop,
    project_to_residual, reinsert_at_end, reinsertion_reserve, residual_vertex_count,
    stitch_prefix_back,
};
use crate::{Graph, TreeDecomposition};

const SEED_ORIGIN: CandidateOrigin = CandidateOrigin {
    stage: Stage::MinDegree,
    seed: 0,
    pass: Pass::Only,
};

/// 4x4 torus: every vertex has degree 4 and no triangles exist, so none of
/// the five preprocessing rules can fire on its vertices.
fn torus_edges(rows: u32, cols: u32, offset: u32) -> Vec<(u32, u32)> {
    let mut edges = Vec::new();
    for r in 0..rows {
        for c in 0..cols {
            let v = offset + r * cols + c;
            let right = offset + r * cols + (c + 1) % cols;
            let down = offset + ((r + 1) % rows) * cols + c;
            edges.push((v, right));
            edges.push((v, down));
        }
    }
    edges
}

#[test]
fn stitch_prefix_back_validates_all_five_reduction_rules_and_chains() {
    // Active core: 4x4 torus on vertices 0..16.
    let mut edges = torus_edges(4, 4, 0);
    let mut next_v = 16u32;

    // 1. Islets (degree 0).
    let _islet_a = next_v;
    let _islet_b = next_v + 1;
    next_v += 2;

    // 2. Twigs: pendant tree attached to torus vertex 0, plus a disconnected
    //    path that peels via twigs down to an islet.
    let t1 = next_v;
    let t2 = next_v + 1;
    let t3 = next_v + 2;
    edges.extend([(0, t1), (t1, t2), (t2, t3)]);
    let p0 = next_v + 3;
    let p1 = next_v + 4;
    let p2 = next_v + 5;
    edges.extend([(p0, p1), (p1, p2)]);
    next_v += 6;

    // 3. Series chain between non-adjacent torus vertices 0 and 5 (adds fill
    //    edge (0, 5)), plus a disconnected 5-cycle that reduces completely.
    let s1 = next_v;
    let s2 = next_v + 1;
    let s3 = next_v + 2;
    edges.extend([(0, s1), (s1, s2), (s2, s3), (s3, 5)]);
    let c0 = next_v + 3;
    for i in 0..5u32 {
        edges.push((c0 + i, c0 + (i + 1) % 5));
    }
    next_v += 8;

    // 4. Simplicial clique: attach a K5 on {1, 2, k1, k2, k3} (note (1, 2) is
    //    already a torus edge). k1..k3 are simplicial of degree 4, raising the
    //    preprocessing treewidth lower bound to 4.
    let k1 = next_v;
    let k2 = next_v + 1;
    let k3 = next_v + 2;
    let clique = [1, 2, k1, k2, k3];
    for i in 0..clique.len() {
        for j in (i + 1)..clique.len() {
            edges.push((clique[i], clique[j]));
        }
    }
    next_v += 3;

    // 5. Almost-simplicial vertex: adjacent to {6, 7, 11}, where (6, 7) and
    //    (7, 11) are torus edges and (6, 11) is a non-edge; degree 3 <= LB = 4,
    //    so almost-simplicial eliminates it and adds fill edge (6, 11).
    let asim = next_v;
    edges.extend([(asim, 6), (asim, 7), (asim, 11)]);
    next_v += 1;

    // 6. Chained series -> simplicial: `ch_s` links non-adjacent torus vertices
    //    (8, 13) by series fill, which makes `ch_sim` (adjacent to {8, 9, 13},
    //    where (8, 9) and (9, 13) are torus edges) become simplicial!
    let ch_s = next_v;
    let ch_sim = next_v + 1;
    edges.extend([
        (ch_s, 8),
        (ch_s, 13),
        (ch_sim, 8),
        (ch_sim, 9),
        (ch_sim, 13),
    ]);
    next_v += 2;

    // 7. Second active residual component: another 4x4 torus so the residual
    //    has multiple disconnected components.
    let torus2_offset = next_v;
    edges.extend(torus_edges(4, 4, torus2_offset));
    next_v += 16;

    let graph = Graph::new(next_v, edges);
    let prebuilt = engine::prebuild(&graph, None);
    assert_eq!(prebuilt.num_active(), 32, "both 4x4 tori stay active");

    // Verify prefix exercised bags of sizes 1 (islet), 2 (twig), 3 (series),
    // >= 4 (almost-simplicial & simplicial).
    let sizes: Vec<usize> = prebuilt.prefix_steps().map(|(_, bag)| bag.len()).collect();
    assert!(sizes.contains(&1), "expected islet bag in {sizes:?}");
    assert!(sizes.contains(&2), "expected twig bag in {sizes:?}");
    assert!(sizes.contains(&3), "expected series bag in {sizes:?}");
    assert!(
        sizes.contains(&4),
        "expected almost-simplicial/chained simplicial bag in {sizes:?}"
    );
    assert!(
        sizes.contains(&5),
        "expected K5 simplicial bag in {sizes:?}"
    );

    // Verify the fill edges from series (0, 5), almost-simplicial (6, 11), and
    // chained series (8, 13) are present in the residual graph.
    let res_graph = prebuilt.residual_graph();
    let local_of = |global: u32| -> u32 {
        prebuilt
            .active_vertices()
            .binary_search(&global)
            .expect("torus vertex is active") as u32
    };
    for (u, v) in [(0, 5), (6, 11), (8, 13)] {
        let edge = (local_of(u), local_of(v));
        assert!(
            res_graph.edges().binary_search(&edge).is_ok(),
            "expected fill edge ({u}, {v}) -> {edge:?} in residual graph"
        );
    }

    // Test both an elimination TD and a trivial single-bag TD covering all vertices.
    let seeds = [
        decompose(&graph, Order::MinDegree, 0, None).unwrap(),
        TreeDecomposition::new(&graph, [(0..next_v).collect::<Vec<_>>()], []).unwrap(),
    ];
    for seed in seeds {
        let projected =
            project_to_residual(&seed, &prebuilt, &graph).expect("seed covers all residual edges");
        projected.decomposition.validate(&projected.graph).unwrap();

        let minimalized_res =
            minimalize_at(projected.decomposition.clone(), &projected.graph, None);
        minimalized_res.validate(&projected.graph).unwrap();
        let stitched_min = stitch_prefix_back(minimalized_res, &prebuilt, &graph);
        stitched_min.validate(&graph).unwrap();
        assert!(stitched_min.treewidth() <= seed.treewidth());

        let (rebuilt_res, _stats) = vertex_rebuild::improve_trusted(
            &projected.graph,
            &projected.decomposition,
            Instant::now() + Duration::from_secs(2),
        );
        rebuilt_res.validate(&projected.graph).unwrap();
        let stitched_reb = stitch_prefix_back(rebuilt_res, &prebuilt, &graph);
        stitched_reb.validate(&graph).unwrap();
        assert!(stitched_reb.treewidth() <= seed.treewidth());
    }
}

#[test]
fn project_to_residual_falls_back_when_series_or_almost_simplicial_fill_edge_is_uncovered() {
    // Case 1: Series fill edge (0, 5) on 4x4 torus + degree-2 vertex 16.
    let mut edges = torus_edges(4, 4, 0);
    edges.extend([(16, 0), (16, 5)]);
    let series_graph = Graph::new(17, edges);
    let prebuilt = engine::prebuild(&series_graph, None);
    assert_eq!(prebuilt.num_active(), 16);

    // Valid TD of `series_graph` where NO bag contains both 0 and 5 (just like
    // a separator-based decomposition such as FlowCutter can emit).
    let b1: Vec<u32> = (0..17).filter(|&v| v != 5).collect();
    let b2: Vec<u32> = (0..17).filter(|&v| v != 0).collect();
    let td = TreeDecomposition::new(&series_graph, [b1, b2], [(0, 1)]).unwrap();
    assert!(
        project_to_residual(&td, &prebuilt, &series_graph).is_none(),
        "uncovered series fill edge (0, 5) must reject residual projection"
    );

    // Verify `reinsert_at_end` falls back safely to the raw graph and narrows it.
    let mut candidates = CandidateSet::best_only()
        .reporting_shape(true)
        .with_deadline(Some(Instant::now() + Duration::from_secs(2)));
    candidates.push(td.clone(), SEED_ORIGIN);
    let mut trace = Vec::new();
    reinsert_at_end(
        &series_graph,
        Some(&prebuilt),
        0,
        PortfolioConfig::standard(),
        &mut candidates,
        &mut TraceSink {
            started: Instant::now(),
            sink: &mut |event| trace.push(event),
        },
    );
    let final_td = candidates.best().unwrap();
    final_td.validate(&series_graph).unwrap();
    assert!(
        final_td.treewidth() < td.treewidth(),
        "raw-graph fallback should still improve the bloated TD"
    );
    assert_eq!(trace.len(), 1);
    assert_eq!(trace[0].stage, Stage::Reinserted);

    // Case 2: Almost-simplicial fill edge (0, 5) uncovered by a valid raw TD.
    let mut asim_edges = torus_edges(4, 4, 0);
    // K5 on {1, 2, 16, 17, 18} raises LB to 4.
    let clique = [1, 2, 16, 17, 18];
    for i in 0..clique.len() {
        for j in (i + 1)..clique.len() {
            asim_edges.push((clique[i], clique[j]));
        }
    }
    // Vertex 19 adjacent to {0, 1, 5}: (0, 1) and (1, 5) exist in torus,
    // (0, 5) does not; deg(19) = 3 <= LB = 4 => almost-simplicial fills (0, 5).
    asim_edges.extend([(19, 0), (19, 1), (19, 5)]);
    let asim_graph = Graph::new(20, asim_edges);
    let asim_prebuilt = engine::prebuild(&asim_graph, None);
    assert_eq!(asim_prebuilt.num_active(), 16);
    let ab1: Vec<u32> = (0..20).filter(|&v| v != 5).collect();
    let ab2: Vec<u32> = (0..20).filter(|&v| v != 0).collect();
    let asim_td = TreeDecomposition::new(&asim_graph, [ab1, ab2], [(0, 1)]).unwrap();
    assert!(
        project_to_residual(&asim_td, &asim_prebuilt, &asim_graph).is_none(),
        "uncovered almost-simplicial fill edge (0, 5) must reject residual projection"
    );
}

/// Build an incidence-like graph: a 15x20 torus core (~300 variable vertices,
/// every vertex degree >= 4 with no triangles so none peel) plus 5,000 degree-2
/// clause vertices connecting local pairs of variables (so every clause peels
/// via the series rule, leaving a ~300-vertex residual).
fn shrunken_incidence_graph(num_clauses: u32) -> Graph {
    let rows = 15u32;
    let cols = 20u32;
    let n_vars = rows * cols; // 300
    let mut edges = torus_edges(rows, cols, 0);
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    let mut next_u32 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 32) as u32
    };
    for i in 0..num_clauses {
        let clause = n_vars + i;
        let r = next_u32() % rows;
        let c = next_u32() % cols;
        let u = r * cols + c;
        // Connect to a nearby variable at Manhattan distance 2 (non-adjacent on
        // the torus so the series rule fires and adds a sparse local chord).
        let (dr, dc) = match next_u32() % 4 {
            0 => (1, 1),
            1 => (1, cols - 1),
            2 => (2, 0),
            _ => (0, 2),
        };
        let v = ((r + dr) % rows) * cols + ((c + dc) % cols);
        edges.push((clause, u));
        edges.push((clause, v));
    }
    Graph::new(n_vars + num_clauses, edges)
}

#[test]
fn incidence_graph_with_5000_degree2_clauses_shrinks_and_reinserts_fast_and_valid() {
    let graph = shrunken_incidence_graph(5_000);
    assert_eq!(graph.num_vertices(), 5_300);

    let prebuilt = engine::prebuild(&graph, None);
    assert!(
        prebuilt.num_active() > 0 && prebuilt.num_active() <= 300,
        "expected ~300 residual vertices, got {}",
        prebuilt.num_active()
    );

    // Verify `reinsertion_reserve` admits the shrunken graph on a 500 ms window
    // using `n_res <= 300`, whereas raw `n = 5_300` would decline it.
    let epoch = Instant::now();
    let window_end = Some(epoch + Duration::from_millis(500));
    assert!(
        reinsertion_reserve(residual_vertex_count(&graph, &prebuilt), epoch, window_end).is_some()
    );
    assert!(reinsertion_reserve(graph.num_vertices(), epoch, window_end).is_none());

    // Start from a valid suboptimal decomposition (min-degree on a 15x20 torus
    // with local chords leaves clear width/mass headroom for vertex reinsertion).
    let start_td = decompose(&graph, Order::MinDegree, 0, None).unwrap();
    let start_compacted = vertex_rebuild::compact(start_td.clone());
    let start_quality = vertex_rebuild::quality(&start_compacted);

    // Residual reinsertion on ~300 vertices.
    let res_budget = Duration::from_secs(3);
    let mut res_candidates = CandidateSet::best_only()
        .reporting_shape(true)
        .with_deadline(Some(Instant::now() + res_budget));
    res_candidates.push(start_td.clone(), SEED_ORIGIN);
    let res_started = Instant::now();
    let mut res_trace = Vec::new();
    reinsert_at_end(
        &graph,
        Some(&prebuilt),
        0,
        PortfolioConfig::standard(),
        &mut res_candidates,
        &mut TraceSink {
            started: res_started,
            sink: &mut |event| res_trace.push(event),
        },
    );
    let res_elapsed = res_started.elapsed();
    let res_winner = res_candidates.best().unwrap();
    res_winner.validate(&graph).unwrap();
    assert_eq!(res_trace.len(), 1);
    assert_eq!(res_trace[0].stage, Stage::Reinserted);

    let res_quality = vertex_rebuild::quality(&vertex_rebuild::compact(res_winner.clone()));
    assert!(
        res_quality < start_quality,
        "residual reinsertion should strictly improve the starting min-degree TD \
         (start tw={}, res tw={})",
        start_quality.0,
        res_quality.0
    );

    // Compare against raw-graph reinsertion given a tight slice matching (or
    // exceeding) what residual needed: residual must match or beat raw quality.
    let raw_budget = res_elapsed.max(Duration::from_millis(50));
    let mut raw_candidates =
        CandidateSet::best_only().with_deadline(Some(Instant::now() + raw_budget));
    raw_candidates.push(start_td, SEED_ORIGIN);
    let raw_started = Instant::now();
    reinsert_at_end(
        &graph,
        None,
        0,
        PortfolioConfig::standard(),
        &mut raw_candidates,
        &mut TraceSink {
            started: raw_started,
            sink: &mut |_| {},
        },
    );
    let raw_winner = raw_candidates.best().unwrap();
    raw_winner.validate(&graph).unwrap();
    let raw_quality = vertex_rebuild::quality(&vertex_rebuild::compact(raw_winner.clone()));
    assert!(
        res_quality <= raw_quality,
        "residual reinsertion (tw={}, elapsed={res_elapsed:?}) should match or beat \
         raw-graph reinsertion (tw={}, budget={raw_budget:?})",
        res_quality.0,
        raw_quality.0
    );
}

#[test]
fn triangulation_refinement_default_cap_is_lifted_and_caller_cap_still_applies() {
    // 2,050 vertices (> old 2,000 cap) shrinking to a 20-vertex 4x5 torus core.
    let mut edges = torus_edges(4, 5, 0);
    for i in 0..2_030u32 {
        let clause = 20 + i;
        let u = i % 20;
        let v = (i + 7) % 20;
        edges.push((clause, u));
        edges.push((clause, v));
    }
    let graph = Graph::new(2_050, edges);
    let prebuilt = engine::prebuild(&graph, None);
    assert!(
        prebuilt.num_active() > 10,
        "residual must stay above caller cap 10 (got {})",
        prebuilt.num_active()
    );
    let weights = vec![1u32; graph.num_vertices() as usize];
    let base = PortfolioConfig::standard().with_sampling_runs(0);

    let mut default_stages = Vec::new();
    let default_out = candidates_traced(&graph, &weights, 0, base, &mut |record| {
        default_stages.push(record.stage);
    })
    .unwrap();
    assert!(
        default_stages.contains(&Stage::Minimalized),
        "default config should run Stage::Minimalized above 2,000 vertices: {default_stages:?}"
    );
    default_out[0].decomposition.validate(&graph).unwrap();

    // Caller cap below the residual size (20) still suppresses Stage::Minimalized.
    let mut capped_stages = Vec::new();
    candidates_traced(
        &graph,
        &weights,
        0,
        base.with_triangulation_refinement(10),
        &mut |record| capped_stages.push(record.stage),
    )
    .unwrap();
    assert!(!capped_stages.contains(&Stage::Minimalized));

    // Disabling explicitly also suppresses Stage::Minimalized.
    let mut off_stages = Vec::new();
    candidates_traced(
        &graph,
        &weights,
        0,
        base.without_triangulation_refinement(),
        &mut |record| off_stages.push(record.stage),
    )
    .unwrap();
    assert!(!off_stages.contains(&Stage::Minimalized));
}

#[test]
fn randomized_residual_projection_and_stitching_always_validates() {
    let mut state = 0x5eed_1234_abcd_ef01u64;
    let mut next_u32 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 32) as u32
    };

    let mut exercised_residual = 0usize;
    let mut exercised_improved = 0usize;

    for case in 0..60u32 {
        let core_n = 10 + (next_u32() % 18);
        let mut edges = Vec::new();
        // Random sparse core.
        for u in 0..core_n {
            for v in (u + 1)..core_n {
                if next_u32() % 100 < (22 + (case % 3) * 10) {
                    edges.push((u, v));
                }
            }
        }
        // Attach random mix of islets, twigs, series vertices, and simplicial triangles.
        let extra = 8 + (next_u32() % 25);
        for k in 0..extra {
            let v = core_n + k;
            match next_u32() % 5 {
                0 => {} // islet
                1 => {
                    let target = next_u32() % v;
                    edges.push((v, target));
                }
                2 | 3 => {
                    let a = next_u32() % core_n;
                    let mut b = next_u32() % core_n;
                    if a == b {
                        b = (a + 1) % core_n;
                    }
                    edges.push((v, a));
                    edges.push((v, b));
                }
                _ => {
                    // Attach to a small clique inside the existing graph.
                    let a = next_u32() % core_n;
                    let b = (a + 1) % core_n;
                    let c = (a + 2) % core_n;
                    edges.extend([(a, b), (b, c), (a, c), (v, a), (v, b), (v, c)]);
                }
            }
        }
        let n = core_n + extra;
        let graph = Graph::new(n, edges);
        let prebuilt = engine::prebuild(&graph, None);
        if prebuilt.num_active() == 0 || prebuilt.num_active() == n as usize {
            continue;
        }
        exercised_residual += 1;

        for order in [Order::MinDegree, Order::MinFill, Order::NestedDissection] {
            let seed_td = decompose(&graph, order, u64::from(case), None).unwrap();
            let Some(projected) = project_to_residual(&seed_td, &prebuilt, &graph) else {
                continue;
            };
            projected.decomposition.validate(&projected.graph).unwrap();

            let min_res = minimalize_at(projected.decomposition.clone(), &projected.graph, None);
            min_res.validate(&projected.graph).unwrap();
            let stitched_min = stitch_prefix_back(min_res, &prebuilt, &graph);
            stitched_min.validate(&graph).unwrap();

            let (reb_res, stats) = vertex_rebuild::improve_trusted(
                &projected.graph,
                &projected.decomposition,
                Instant::now() + Duration::from_millis(200),
            );
            reb_res.validate(&projected.graph).unwrap();
            let stitched_reb = stitch_prefix_back(reb_res, &prebuilt, &graph);
            stitched_reb.validate(&graph).unwrap();
            if stats.improved > 0 {
                exercised_improved += 1;
            }
        }
    }

    assert!(
        exercised_residual >= 30,
        "stress suite must exercise residual projection across diverse graphs (got {exercised_residual})"
    );
    assert!(
        exercised_improved > 0,
        "stress suite must exercise improving residual rebuilds"
    );
}

#[test]
fn residual_reinsertion_rejects_non_improving_stitched_result_and_updates_candidate_set() {
    // 4x4 torus + 40 degree-2 clauses, ensuring residual runs cleanly inside
    // `reinsert_at_end` and accepts valid improvements via `CandidateSet`.
    let mut edges = torus_edges(4, 4, 0);
    for i in 0..40u32 {
        let clause = 16 + i;
        let u = i % 16;
        let v = (i + 5) % 16;
        edges.push((clause, u));
        edges.push((clause, v));
    }
    let graph = Graph::new(56, edges);
    let prebuilt = engine::prebuild(&graph, None);
    assert_eq!(prebuilt.num_active(), 16);

    // Suboptimal valid TD covering all vertices (bloated single bag).
    let bloated = TreeDecomposition::new(&graph, [(0..56).collect::<Vec<_>>()], []).unwrap();
    let mut candidates = CandidateSet::best_only()
        .reporting_shape(true)
        .with_deadline(Some(Instant::now() + Duration::from_secs(2)));
    candidates.push(bloated.clone(), SEED_ORIGIN);

    let mut trace = Vec::new();
    reinsert_at_end(
        &graph,
        Some(&prebuilt),
        0,
        PortfolioConfig::standard(),
        &mut candidates,
        &mut TraceSink {
            started: Instant::now(),
            sink: &mut |event| trace.push(event),
        },
    );
    let best = candidates.best().unwrap();
    best.validate(&graph).unwrap();
    assert!(best.treewidth() < bloated.treewidth());
    assert!(matches!(
        trace[0].outcome,
        CandidateOutcome::Produced { best: true, .. }
    ));
}

#[test]
fn post_reinsert_merge_skips_when_patience_is_halving_or_merge_loop_disabled() {
    let graph = Graph::new(20, torus_edges(4, 5, 0));
    let seed_td = decompose(&graph, Order::MinDegree, 0, None).unwrap();

    let run_metered = |config: PortfolioConfig| -> (TreeDecomposition, u64) {
        let epoch = Instant::now();
        let _clock = crate::meter::arm(epoch);
        let before = crate::meter::units_spent();
        let mut candidates =
            CandidateSet::best_only().with_deadline(Some(epoch + Duration::from_millis(150)));
        candidates.push(seed_td.clone(), SEED_ORIGIN);
        reinsert_at_end(
            &graph,
            None,
            0,
            config,
            &mut candidates,
            &mut TraceSink {
                started: epoch,
                sink: &mut |_| {},
            },
        );
        let spent = crate::meter::units_spent() - before;
        let out = candidates.into_decompositions().into_iter().next().unwrap();
        (out, spent)
    };

    let budgeted = PortfolioConfig::standard_with_budget(Duration::from_millis(150));
    let (without_merge_td, units_without_merge) = run_metered(budgeted.without_merge_loop());
    let (halving_td, units_halving) = run_metered(
        budgeted.with_sampling_patience(SamplingPatience::Halving { min_restarts: 50 }),
    );
    let (small_gate_td, units_small_gate) = run_metered(budgeted.with_merge_loop(10));

    assert_eq!(
        units_halving, units_without_merge,
        "Halving sampling patience must not run the post-reinsertion merge loop"
    );
    assert_eq!(halving_td.to_td(), without_merge_td.to_td());
    assert_eq!(
        units_small_gate, units_without_merge,
        "a merge-loop vertex gate below work_graph size must skip the tail"
    );
    assert_eq!(small_gate_td.to_td(), without_merge_td.to_td());

    // Direct check: a paused initial vertex_rebuild must also skip with zero work.
    {
        let epoch = Instant::now();
        let _clock = crate::meter::arm(epoch);
        let before = crate::meter::units_spent();
        let (unchanged, rounds) = post_reinsert_merge_loop(
            &graph,
            without_merge_td.clone(),
            vertex_rebuild::Stop::Paused,
            0,
            budgeted,
            epoch + Duration::from_millis(150),
        );
        assert_eq!(rounds, 0);
        assert_eq!(crate::meter::units_spent() - before, 0);
        assert_eq!(unchanged.to_td(), without_merge_td.to_td());
    }

    // With patience Off and merge_loop enabled, the tail actually runs and is monotone.
    let (with_merge_td, units_with_merge) = run_metered(budgeted);
    with_merge_td.validate(&graph).unwrap();
    assert!(
        units_with_merge > units_without_merge,
        "expected post-reinsertion merge loop to execute when eligible ({units_with_merge} vs {units_without_merge})"
    );
    assert!(
        vertex_rebuild::quality(&vertex_rebuild::compact(with_merge_td))
            <= vertex_rebuild::quality(&vertex_rebuild::compact(without_merge_td))
    );
}

#[test]
fn post_reinsert_merge_is_valid_and_strictly_monotone_on_raw_and_shrunken_residuals() {
    let mut state = 0x1234_5678_9abc_def0u64;
    let mut next_u32 = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 32) as u32
    };

    let run_pair =
        |graph: &Graph, prebuilt: Option<&engine::Prebuilt>, seed_td: &TreeDecomposition| {
            let run_one = |config: PortfolioConfig| -> (TreeDecomposition, u64) {
                let epoch = Instant::now();
                let _clock = crate::meter::arm(epoch);
                let before = crate::meter::units_spent();
                let mut candidates = CandidateSet::best_only()
                    .with_deadline(Some(epoch + Duration::from_millis(120)));
                candidates.push(seed_td.clone(), SEED_ORIGIN);
                reinsert_at_end(
                    graph,
                    prebuilt,
                    0,
                    config,
                    &mut candidates,
                    &mut TraceSink {
                        started: epoch,
                        sink: &mut |_| {},
                    },
                );
                let spent = crate::meter::units_spent() - before;
                let td = candidates.into_decompositions().into_iter().next().unwrap();
                (td, spent)
            };
            let budgeted = PortfolioConfig::standard_with_budget(Duration::from_millis(120));
            let (base_td, base_units) = run_one(budgeted.without_merge_loop());
            let (merged_td, merged_units) = run_one(budgeted);
            base_td.validate(graph).unwrap();
            merged_td.validate(graph).unwrap();
            let base_q = vertex_rebuild::quality(&vertex_rebuild::compact(base_td));
            let merged_q = vertex_rebuild::quality(&vertex_rebuild::compact(merged_td));
            assert!(
                merged_q <= base_q,
                "post-reinsertion merge regressed width/mass: merged tw={} vs base tw={}",
                merged_q.0,
                base_q.0
            );
            (base_units, merged_units)
        };

    // Part 1: raw <= 2,000-vertex graphs.
    let mut raw_ran_merge = 0usize;
    for case in 0..10u32 {
        let n = 16 + (next_u32() % 18);
        let mut edges = Vec::new();
        for u in 0..n {
            for v in (u + 1)..n {
                if next_u32() % 100 < (24 + (case % 3) * 8) {
                    edges.push((u, v));
                }
            }
        }
        let graph = Graph::new(n, edges);
        let seed_td = decompose(&graph, Order::MinDegree, u64::from(case), None).unwrap();
        let (base_units, merged_units) = run_pair(&graph, None, &seed_td);
        if merged_units > base_units {
            raw_ran_merge += 1;
        }
    }
    assert!(
        raw_ran_merge >= 5,
        "expected post-reinsertion merge loop to execute on raw <=2k graphs (got {raw_ran_merge})"
    );

    // Part 2: shrunken residual graph with raw n > 2,000 and residual n_res = 20 <= 2,000.
    let mut big_edges = torus_edges(4, 5, 0);
    for i in 0..2_030u32 {
        let clause = 20 + i;
        big_edges.push((clause, i % 20));
        big_edges.push((clause, (i + 7) % 20));
    }
    let big_graph = Graph::new(2_050, big_edges);
    let big_prebuilt = engine::prebuild(&big_graph, None);
    assert!(big_graph.num_vertices() > 2_000);
    assert!(big_prebuilt.num_active() > 0 && big_prebuilt.num_active() <= 20);
    let big_seed = decompose(&big_graph, Order::MinDegree, 0, None).unwrap();
    let (big_base_units, big_merged_units) = run_pair(&big_graph, Some(&big_prebuilt), &big_seed);
    assert!(
        big_merged_units > big_base_units,
        "shrunken residual <= gate must trigger post-reinsertion merge even when raw n > 2,000 \
         ({big_merged_units} vs {big_base_units})"
    );

    // Part 3: diverse randomized shrunken residual graphs.
    let mut res_ran_merge = 0usize;
    for case in 0..8u32 {
        let core_n = 14 + (next_u32() % 10);
        let mut edges = Vec::new();
        for u in 0..core_n {
            for v in (u + 1)..core_n {
                if next_u32() % 100 < 30 {
                    edges.push((u, v));
                }
            }
        }
        let extra = 20 + (next_u32() % 20);
        for k in 0..extra {
            let v = core_n + k;
            let a = next_u32() % core_n;
            let mut b = next_u32() % core_n;
            if a == b {
                b = (a + 1) % core_n;
            }
            edges.push((v, a));
            edges.push((v, b));
        }
        let graph = Graph::new(core_n + extra, edges);
        let prebuilt = engine::prebuild(&graph, None);
        if prebuilt.num_active() == 0 || prebuilt.num_active() >= graph.num_vertices() as usize {
            continue;
        }
        let seed_td = decompose(&graph, Order::MinDegree, u64::from(case), None).unwrap();
        let (base_units, merged_units) = run_pair(&graph, Some(&prebuilt), &seed_td);
        if merged_units > base_units {
            res_ran_merge += 1;
        }
    }
    assert!(
        res_ran_merge >= 4,
        "expected post-reinsertion merge loop to execute on shrunken residuals (got {res_ran_merge})"
    );
}
