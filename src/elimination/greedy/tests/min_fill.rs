use crate::elimination::execution::{Cutoff, ElimExit, ElimSink, ElimStop};
use crate::elimination::graph::EliminationGraph;
use crate::elimination::greedy::min_fill::*;
use crate::elimination::greedy::sampling::{
    SampleDraw, SampleSeed, eliminate_sampled_fill_degree, eliminate_sampled_min_fill,
};

#[test]
fn path_graph_eliminates_from_endpoints() {
    let mut g = EliminationGraph::from_edges(4, &[(0, 1), (1, 2), (2, 3)]);
    let salt = vec![0u32; 4];
    let mut bags = Vec::new();
    let mut rank = Vec::new();
    let sink = ElimSink::new(&mut bags, &mut rank, 0);
    eliminate_min_fill::<false>(&mut g, &salt, sink, ElimStop::default());
    assert_eq!(bags.len(), 4);
    let first = bags[0][0];
    assert!(first == 0 || first == 3);
    assert_eq!(g.num_active, 0);
}

#[test]
fn triangle_eliminates_in_three_steps() {
    let mut g = EliminationGraph::from_edges(3, &[(0, 1), (0, 2), (1, 2)]);
    let salt = vec![0u32; 3];
    let mut bags = Vec::new();
    let mut rank = Vec::new();
    let sink = ElimSink::new(&mut bags, &mut rank, 0);
    eliminate_min_fill::<false>(&mut g, &salt, sink, ElimStop::default());
    assert_eq!(bags.len(), 3);
    assert_eq!(bags[0].len(), 3);
}

#[test]
fn min_fill_rechecks_vertices_two_hops_from_an_elimination() {
    let edges = [
        (0, 3),
        (0, 4),
        (0, 5),
        (1, 3),
        (1, 4),
        (1, 5),
        (2, 3),
        (2, 4),
        (2, 5),
    ];
    let mut graph = EliminationGraph::from_edges(6, &edges);
    let salt = vec![0; 6];
    let mut bags = Vec::new();
    let mut rank = Vec::new();
    let sink = ElimSink::new(&mut bags, &mut rank, 0);

    eliminate_min_fill::<false>(&mut graph, &salt, sink, ElimStop::default());

    assert_eq!(bags[0][0], 0);
    assert_eq!(
        bags[1][0], 1,
        "eliminating 0 makes vertex 1 simplicial, so it must precede a vertex with positive fill",
    );
}

#[test]
fn sampled_min_fill_rechecks_vertices_two_hops_from_an_elimination() {
    let edges = [
        (0, 3),
        (0, 4),
        (0, 5),
        (1, 3),
        (1, 4),
        (1, 5),
        (2, 3),
        (2, 4),
        (2, 5),
    ];
    let mut graph = EliminationGraph::from_edges(6, &edges);
    let weights = vec![1; 6];
    let mut bags = Vec::new();
    let mut rank = Vec::new();
    let sink = ElimSink::new(&mut bags, &mut rank, 0);

    eliminate_sampled_min_fill(
        &mut graph,
        SampleDraw {
            weights: &weights,
            band: 0,
            seed: 0,
        },
        sink,
        ElimStop::default(),
        SampleSeed::default(),
        &mut crate::elimination::greedy::SampleScratch::new(),
    );

    let mut reference = EliminationGraph::from_edges(6, &edges);
    for (step, bag) in bags.iter().enumerate() {
        let selected = bag[0];
        let selected_fill = reference.fill_count_of_bs(selected);
        let minimum_fill = (0..6)
            .filter(|&vertex| reference.active[vertex])
            .map(|vertex| reference.fill_count_of_bs(vertex as u32))
            .min()
            .unwrap();
        assert_eq!(
            selected_fill, minimum_fill,
            "step {step} selected vertex {selected} with fill {selected_fill}, minimum {minimum_fill}",
        );
        reference.eliminate(selected);
    }
}

fn assert_sampled_fill_degree_minimizes_score(degree_coefficient: i8) {
    let edges = [
        (0, 1),
        (0, 2),
        (0, 3),
        (1, 2),
        (1, 3),
        (2, 3),
        (0, 4),
        (1, 5),
        (2, 6),
    ];
    let mut graph = EliminationGraph::from_edges(7, &edges);
    let weights = vec![1; 7];
    let mut bags = Vec::new();
    let mut rank = Vec::new();
    let sink = ElimSink::new(&mut bags, &mut rank, 0);

    eliminate_sampled_fill_degree(
        &mut graph,
        SampleDraw {
            weights: &weights,
            band: 0,
            seed: 0,
        },
        sink,
        ElimStop::default(),
        SampleSeed::default(),
        degree_coefficient,
        &mut crate::elimination::greedy::SampleScratch::new(),
    );

    let mut reference = EliminationGraph::from_edges(7, &edges);
    for (step, bag) in bags.iter().enumerate() {
        let selected = bag[0];
        let selected_score = reference.fill_count_of_bs(selected) as i64
            + i64::from(degree_coefficient) * reference.degree(selected) as i64;
        let minimum_score = (0..7)
            .filter(|&vertex| reference.active[vertex])
            .map(|vertex| {
                reference.fill_count_of_bs(vertex as u32) as i64
                    + i64::from(degree_coefficient) * reference.degree(vertex as u32) as i64
            })
            .min()
            .unwrap();
        assert_eq!(
            selected_score, minimum_score,
            "step {step} selected vertex {selected} with score {selected_score}, minimum {minimum_score}",
        );
        reference.eliminate(selected);
    }
}

#[test]
fn sampled_fill_degree_selects_a_minimum_score() {
    for degree_coefficient in [1, -1, -2, -16] {
        assert_sampled_fill_degree_minimizes_score(degree_coefficient);
    }
}

/// Four hubs and `leaves` vertices of degree three, each leaf joined to three
/// of the four hubs. Scoring one leaf reads all three hub rows, so a vertex of
/// degree three costs as much as tens of thousands of ordinary ones — the shape
/// an incidence graph's clause and variable vertices have.
fn hub_graph(leaves: u32) -> (u32, Vec<(u32, u32)>) {
    let hubs = 4;
    let edges = (0..leaves)
        .flat_map(|leaf| {
            let vertex = hubs + leaf;
            let skipped = leaf % hubs;
            (0..hubs)
                .filter(move |hub| *hub != skipped)
                .map(move |hub| (hub, vertex))
        })
        .collect();
    (hubs + leaves, edges)
}

#[test]
fn the_seeding_scan_stops_within_a_millisecond_of_the_hard_deadline() {
    let (n, edges) = hub_graph(20_000);
    let mut graph = EliminationGraph::from_edges(n, &edges);
    let salt = vec![0u32; n as usize];
    let mut bags = Vec::new();
    let mut rank = Vec::new();
    let sink = ElimSink::new(&mut bags, &mut rank, 0);

    let epoch = std::time::Instant::now();
    let _meter = crate::meter::arm(epoch);
    let deadline = epoch + std::time::Duration::from_millis(1);
    let exit = eliminate_min_fill::<false>(
        &mut graph,
        &salt,
        sink,
        ElimStop {
            soft_deadline: None,
            hard_deadline: Some(deadline),
            width_bound: None,
        },
    );

    assert_eq!(exit, ElimExit::DeadlineReached(Cutoff::Hard));
    let overrun = crate::meter::now().saturating_duration_since(deadline);
    assert!(
        overrun <= std::time::Duration::from_millis(1),
        "the seeding scan ran {overrun:?} past the hard deadline",
    );
}

/// A four-cycle 0-1-2-3-0 with a fifth vertex joined to the adjacent pair
/// 0-1. The fills are 2, 2, 1, 1, 0, so the minimum bucket holds vertex 4
/// alone and a band of one adds vertices 2 and 3 to it.
const BAND_EDGES: [(u32, u32); 6] = [(0, 1), (1, 2), (2, 3), (0, 3), (0, 4), (1, 4)];

/// Run the sampled min-fill core over `BAND_EDGES` at `seed` with `band`,
/// checking on the way that every bag is the drawn vertex with its live
/// neighbours and that the draw came from inside the band. Returns the drawn
/// vertices in elimination order.
fn band_run(band: u64, seed: u64) -> Vec<u32> {
    let mut graph = EliminationGraph::from_edges(5, &BAND_EDGES);
    let weights = vec![1; 5];
    let mut bags = Vec::new();
    let mut rank = Vec::new();
    let sink = ElimSink::new(&mut bags, &mut rank, 0);

    eliminate_sampled_min_fill(
        &mut graph,
        SampleDraw {
            weights: &weights,
            band,
            seed,
        },
        sink,
        ElimStop::default(),
        SampleSeed::default(),
        &mut crate::elimination::greedy::SampleScratch::new(),
    );

    let mut reference = EliminationGraph::from_edges(5, &BAND_EDGES);
    let mut drawn = Vec::new();
    for (step, bag) in bags.iter().enumerate() {
        let selected = bag[0];
        let mut neighbours = reference.live_neighbours(selected);
        neighbours.sort_unstable();
        let mut recorded = bag[1..].to_vec();
        recorded.sort_unstable();
        assert_eq!(
            recorded, neighbours,
            "step {step} recorded a bag that is not vertex {selected} with its live neighbours",
        );
        let selected_fill = reference.fill_count_of_bs(selected);
        let minimum_fill = (0..5)
            .filter(|&vertex| reference.active[vertex])
            .map(|vertex| reference.fill_count_of_bs(vertex as u32))
            .min()
            .unwrap();
        assert!(
            selected_fill <= minimum_fill + band,
            "step {step} drew vertex {selected} with fill {selected_fill}, minimum {minimum_fill}, band {band}",
        );
        reference.eliminate(selected);
        drawn.push(selected);
    }
    drawn
}

#[test]
fn a_band_of_zero_draws_only_the_minimum_fill() {
    for seed in 0..16 {
        let drawn = band_run(0, seed);
        assert_eq!(drawn.len(), 5);
        assert_eq!(
            drawn[0], 4,
            "vertex 4 is the only one at the minimum fill, so it is drawn first at seed {seed}",
        );
    }
}

#[test]
fn a_band_of_one_draws_outside_the_minimum_fill() {
    let outside = (0..16)
        .map(|seed| band_run(1, seed))
        .filter(|drawn| drawn[0] != 4)
        .count();
    assert!(
        outside > 0,
        "a band of one puts vertices 2 and 3 in the first draw, so some seed opens on one",
    );
}

/// A heap entry is its key and nothing else. A seeding scan pushes one per
/// active vertex and every score update pushes another, so a field that
/// repeats part of the key is paid for tens of millions of times over.
#[test]
fn a_heap_entry_carries_nothing_beside_its_key() {
    use std::cmp::Reverse;
    use std::mem::size_of;

    type Key = (
        Reverse<u64>,
        Reverse<usize>,
        Reverse<u32>,
        Reverse<u32>,
        u64,
    );
    assert_eq!(size_of::<HeapEntry<false>>(), size_of::<Key>());
    assert_eq!(size_of::<HeapEntry<true>>(), size_of::<Key>());
}

#[test]
fn min_fill_enforces_hard_deadline_inside_prepare_and_reports_hard_cutoff() {
    // Complete bipartite K_{600, 600}: n = 1200 > CHEAP_MODE_MAX_ACTIVE.
    // Seeding scans all 1200 vertices (~18 ms metered), then the first
    // elimination's `FillAffected::prepare` inspects 179,700 fill edges
    // (~2.5 ms metered). With soft_deadline = None and hard_deadline set just
    // past seeding, `prepare` must stop at the hard deadline and report
    // Cutoff::Hard rather than running to completion or reporting Cutoff::Soft.
    let side = 600u32;
    let n = 2 * side;
    let mut edges = Vec::with_capacity((side * side) as usize);
    for u in 0..side {
        for v in side..n {
            edges.push((u, v));
        }
    }
    let mut probe = EliminationGraph::from_edges(n, &edges);
    let mut graph = probe.clone();
    let salt = vec![0u32; n as usize];

    // Measure exact metered seeding work on this graph.
    let seed_epoch = std::time::Instant::now();
    let _seed_meter = crate::meter::arm(seed_epoch);
    let mut scratch = crate::elimination::greedy::FillScratch::new(n as usize);
    for v in 0..n {
        let _ = scratch.fill_count_of(&probe, v);
    }
    // Add the heap-push charge for all n active vertices plus 1 ms headroom so
    // the deadline expires inside step 0's `prepare`, not during seeding.
    let seed_ms = crate::meter::now()
        .saturating_duration_since(seed_epoch)
        .as_millis() as u64
        + 1;
    drop(_seed_meter);
    let _ = &mut probe;

    let epoch = std::time::Instant::now();
    let _meter = crate::meter::arm(epoch);
    let deadline = epoch + std::time::Duration::from_millis(seed_ms);
    let mut bags = Vec::new();
    let mut rank = Vec::new();
    let sink = ElimSink::new(&mut bags, &mut rank, 0);
    let exit = eliminate_min_fill::<false>(
        &mut graph,
        &salt,
        sink,
        ElimStop {
            soft_deadline: None,
            hard_deadline: Some(deadline),
            width_bound: None,
        },
    );

    assert_eq!(exit, ElimExit::DeadlineReached(Cutoff::Hard));
    let overrun = crate::meter::now().saturating_duration_since(deadline);
    assert!(
        overrun <= std::time::Duration::from_millis(1),
        "prepare ran {overrun:?} past the hard deadline"
    );
}

#[test]
fn weighted_min_fill_enters_cheap_mode_on_small_soft_deadline_and_aborts_on_large_residual() {
    use std::time::{Duration, Instant};

    use crate::elimination::build_td::build_td_from_ranked_bags;
    use crate::elimination::execution::ElimSteps;
    use crate::elimination::greedy::FillScratch;

    let complete_bipartite_edges = |side: u32| -> Vec<(u32, u32)> {
        let mut edges = Vec::with_capacity((side * side) as usize);
        for u in 0..side {
            for v in side..(2 * side) {
                edges.push((u, v));
            }
        }
        edges
    };

    // 1. Small residual (n = 80 <= CHEAP_MODE_MAX_ACTIVE): an already-expired
    // soft deadline degrades immediately in scan_fill (Seeded::CheapMode) and
    // finishes a valid decomposition.
    let small_n = 80u32;
    let small_edges = complete_bipartite_edges(40);
    let small_weights: Vec<u64> = (0..small_n).map(|v| 1 + u64::from(v % 7)).collect();
    let small_salt: Vec<u32> = (0..small_n).collect();
    let small_options = FillOptions {
        weights: Some(&small_weights),
        ranked_tail: true,
    };
    let small_input = crate::Graph::new(small_n, small_edges.clone());

    let epoch = Instant::now();
    let _meter = crate::meter::arm(epoch);
    let mut g_seed_cheap = EliminationGraph::from_edges(small_n, &small_edges);
    let mut steps = ElimSteps::default();
    let exit = eliminate_min_fill_with::<false>(
        &mut g_seed_cheap,
        &small_salt,
        small_options,
        steps.sink(),
        ElimStop {
            soft_deadline: Some(epoch),
            hard_deadline: None,
            width_bound: None,
        },
    );
    drop(_meter);
    assert_eq!(exit, ElimExit::Complete);
    assert_eq!(g_seed_cheap.num_active, 0);
    assert_eq!(steps.bags.len(), small_n as usize);
    let mut rank = vec![0u32; small_n as usize];
    for &(v, step) in &steps.rank_pairs {
        rank[v as usize] = step as u32;
    }
    build_td_from_ranked_bags(steps.bags, &rank)
        .validate(&small_input)
        .unwrap();

    // 2. Small residual mid-run transition: measure exact seeding work so
    // scan_fill finishes Ready and step 0 crosses the soft deadline, triggering
    // cheap mode mid-elimination while still completing cleanly.
    let probe_small = EliminationGraph::from_edges(small_n, &small_edges);
    let probe_epoch = Instant::now();
    let _probe_meter = crate::meter::arm(probe_epoch);
    let start_units = crate::meter::units_spent();
    let mut scratch = FillScratch::new(small_n as usize);
    let mut nbrs = Vec::new();
    for v in 0..small_n {
        let _ = scratch.weighted_fill_and_nbr_weight(&probe_small, v, &small_weights, &mut nbrs);
    }
    let small_seed_total = (crate::meter::units_spent() - start_units) + u64::from(small_n) * 100;
    drop(_probe_meter);

    let unit_ms = crate::meter::UNITS_PER_MS;
    let small_stop_ms = (small_seed_total + 2_000).div_ceil(unit_ms);
    let small_pre = small_stop_ms * unit_ms - small_seed_total - 2_000;
    let mid_epoch = Instant::now();
    let _mid_meter = crate::meter::arm(mid_epoch);
    crate::meter::charge(small_pre);
    let mut g_mid_cheap = probe_small.clone();
    let mut mid_steps = ElimSteps::default();
    let mid_exit = eliminate_min_fill_with::<false>(
        &mut g_mid_cheap,
        &small_salt,
        small_options,
        mid_steps.sink(),
        ElimStop {
            soft_deadline: Some(mid_epoch + Duration::from_millis(small_stop_ms)),
            hard_deadline: None,
            width_bound: None,
        },
    );
    drop(_mid_meter);
    assert_eq!(mid_exit, ElimExit::Complete);
    assert_eq!(g_mid_cheap.num_active, 0);
    assert_eq!(mid_steps.bags.len(), small_n as usize);
    let mut mid_rank = vec![0u32; small_n as usize];
    for &(v, step) in &mid_steps.rank_pairs {
        mid_rank[v as usize] = step as u32;
    }
    build_td_from_ranked_bags(mid_steps.bags, &mid_rank)
        .validate(&small_input)
        .unwrap();

    // 3. Large residual (n = 600 > CHEAP_MODE_MAX_ACTIVE): soft deadline crossed
    // inside step 0's prepare_weighted must return Cutoff::Soft instead of
    // entering cheap mode.
    let large_n = 600u32;
    let large_edges = complete_bipartite_edges(300);
    let large_weights = vec![2u64; large_n as usize];
    let large_salt: Vec<u32> = (0..large_n).collect();
    let probe_large = EliminationGraph::from_edges(large_n, &large_edges);

    let probe_epoch = Instant::now();
    let _probe_meter = crate::meter::arm(probe_epoch);
    let start_units = crate::meter::units_spent();
    let mut large_scratch = FillScratch::new(large_n as usize);
    let mut large_nbrs = Vec::new();
    for v in 0..large_n {
        let _ = large_scratch.weighted_fill_and_nbr_weight(
            &probe_large,
            v,
            &large_weights,
            &mut large_nbrs,
        );
    }
    let large_seed_total = (crate::meter::units_spent() - start_units) + u64::from(large_n) * 100;
    drop(_probe_meter);

    let large_stop_ms = (large_seed_total + 50_000).div_ceil(unit_ms);
    let large_pre = large_stop_ms * unit_ms - large_seed_total - 50_000;
    let large_epoch = Instant::now();
    let _large_meter = crate::meter::arm(large_epoch);
    crate::meter::charge(large_pre);
    let mut g_large = probe_large;
    let mut large_steps = ElimSteps::default();
    let large_exit = eliminate_min_fill_with::<false>(
        &mut g_large,
        &large_salt,
        FillOptions {
            weights: Some(&large_weights),
            ranked_tail: true,
        },
        large_steps.sink(),
        ElimStop {
            soft_deadline: Some(large_epoch + Duration::from_millis(large_stop_ms)),
            hard_deadline: None,
            width_bound: None,
        },
    );
    drop(_large_meter);
    assert_eq!(large_exit, ElimExit::DeadlineReached(Cutoff::Soft));
    assert!(g_large.num_active > 512);
}
