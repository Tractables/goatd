use super::{DEFAULT_MAX_ROUNDS, DEFAULT_PATIENCE, DEFAULT_TOLERANCE, Embedding, MAX_DIM, Moving};
use crate::Graph;
use crate::tests::td_fixture::grid;

/// The path `0 — 1 — … — (n-1)`.
fn path(length: u32) -> Graph {
    Graph::new(length, (0..length.saturating_sub(1)).map(|v| (v, v + 1)))
}

/// Settle `graph` with the usual stopping rule.
fn settle(graph: &Graph, dim: usize, seed: u64, max_rounds: usize) -> Embedding {
    Embedding::compute(
        graph,
        dim,
        seed,
        max_rounds,
        5,
        DEFAULT_TOLERANCE,
        &mut || false,
    )
}

/// Every entry of the coordinate covariance, over `vertices`.
fn covariance(embedding: &Embedding, vertices: &[u32]) -> Vec<f64> {
    let count = vertices.len() as f64;
    let dim = embedding.dim();
    let mut mean = vec![0.0f64; dim];
    for &vertex in vertices {
        for (axis, value) in embedding.coord(vertex).iter().enumerate() {
            mean[axis] += f64::from(*value);
        }
    }
    for value in &mut mean {
        *value /= count;
    }
    let mut entries = vec![0.0f64; dim * dim];
    for &vertex in vertices {
        let row = embedding.coord(vertex);
        for i in 0..dim {
            for j in 0..dim {
                entries[i * dim + j] +=
                    (f64::from(row[i]) - mean[i]) * (f64::from(row[j]) - mean[j]);
            }
        }
    }
    for entry in &mut entries {
        *entry /= count;
    }
    entries
}

/// Every entry of the covariance is within `1e-3` of the identity's.
fn assert_whitened(entries: &[f64], dim: usize) {
    for i in 0..dim {
        for j in 0..dim {
            let expected = if i == j { 1.0 } else { 0.0 };
            assert!(
                (entries[i * dim + j] - expected).abs() < 1e-3,
                "covariance[{i}][{j}] is {}, expected {expected}",
                entries[i * dim + j]
            );
        }
    }
}

/// The vertices in the order their tie weights draw them.
fn weight_order(weights: &[u32]) -> Vec<u32> {
    let mut order: Vec<u32> = (0..weights.len() as u32).collect();
    order.sort_by_key(|&vertex| weights[vertex as usize]);
    order
}

#[test]
fn a_path_comes_out_monotone_along_its_only_axis() {
    // The ends of a path separate slowly, so this one runs to the round cap
    // rather than to the usual tolerance.
    let embedding = Embedding::compute(&path(50), 1, 7, 3_000, 5, 1e-12, &mut || false);

    let line: Vec<f32> = (0..50).map(|vertex| embedding.coord(vertex)[0]).collect();
    let increasing = line.windows(2).all(|pair| pair[0] < pair[1]);
    let decreasing = line.windows(2).all(|pair| pair[0] > pair[1]);
    assert!(
        increasing || decreasing,
        "the axis of a path must follow the path: {line:?}"
    );
}

#[test]
fn a_grid_puts_its_corners_farthest_from_the_centre() {
    let embedding = settle(&grid(10), 2, 1, 2_000);

    let mut by_eccentricity: Vec<u32> = (0..100).collect();
    by_eccentricity.sort_by(|&left, &right| {
        embedding
            .eccentricity(right)
            .total_cmp(&embedding.eccentricity(left))
    });
    let mut farthest = by_eccentricity[..4].to_vec();
    farthest.sort_unstable();
    assert_eq!(farthest, vec![0, 9, 90, 99]);
}

#[test]
fn whitening_leaves_axes_of_unit_variance_and_no_correlation() {
    let embedding = settle(&grid(10), 3, 1, 200);
    let every_vertex: Vec<u32> = (0..embedding.num_vertices() as u32).collect();

    assert_whitened(&covariance(&embedding, &every_vertex), embedding.dim());
}

#[test]
fn tie_weights_run_from_the_most_peripheral_vertex_to_the_most_central() {
    let embedding = settle(&grid(6), 2, 3, 500);
    let count = embedding.num_vertices();
    let peripheral_first = embedding.rank_weights(true);

    assert_eq!(peripheral_first.len(), count);
    assert_eq!(peripheral_first.iter().copied().min(), Some(0));
    assert_eq!(peripheral_first.iter().copied().max(), Some(u32::MAX));
    let eccentricities = |weights: &[u32]| {
        weight_order(weights)
            .into_iter()
            .map(|vertex| embedding.eccentricity(vertex))
            .collect::<Vec<f32>>()
    };
    assert!(
        eccentricities(&peripheral_first)
            .windows(2)
            .all(|pair| pair[0] >= pair[1]),
        "weight 0 is the most peripheral vertex"
    );
    assert!(
        eccentricities(&embedding.rank_weights(false))
            .windows(2)
            .all(|pair| pair[0] <= pair[1]),
        "the flipped sign puts the most central vertex first"
    );
}

#[test]
fn one_seed_gives_one_cloud() {
    let graph = grid(6);
    let first = settle(&graph, 3, 11, 100);
    let again = settle(&graph, 3, 11, 100);
    let other_seed = settle(&graph, 3, 12, 100);

    assert_eq!(first, again);
    assert_ne!(first, other_seed);
}

#[test]
fn the_stop_signal_ends_the_round_loop() {
    let graph = grid(6);
    let mut rounds = 0;
    let mut stop = || {
        rounds += 1;
        true
    };

    let embedding = Embedding::compute(&graph, 2, 0, 100, 100, DEFAULT_TOLERANCE, &mut stop);

    assert_eq!(rounds, 1, "the loop must not start a second round");
    assert_eq!(embedding.num_vertices(), 36);
}

#[test]
fn a_settled_cloud_stops_before_the_round_cap() {
    let graph = grid(6);
    let mut rounds = 0;
    let mut stop = || {
        rounds += 1;
        false
    };

    Embedding::compute(&graph, 2, 4, 5_000, 5, DEFAULT_TOLERANCE, &mut stop);

    assert!(
        rounds < 5_000,
        "a settled cloud must stop the loop, ran {rounds} rounds"
    );
}

#[test]
fn the_settling_test_ignores_a_rotated_frame() {
    // Four vertices on a path, and the same cloud turned a quarter turn:
    // (x, y) becomes (-y, x). Whitening can hand back a frame like this from
    // one round to the next when two eigenvalues are close.
    let coords: [f32; 8] = [0.0, 1.0, 2.0, -1.0, -0.5, 0.25, 1.5, 3.0];
    let turned: Vec<f32> = coords
        .as_chunks::<2>()
        .0
        .iter()
        .flat_map(|row| [-row[1], row[0]])
        .collect();
    let starts: [usize; 5] = [0, 1, 3, 5, 6];
    let targets: [u32; 6] = [1, 0, 2, 1, 3, 2];
    let moving = Moving::All(4);

    assert!(
        super::is_settled_dim::<2>(&coords, &turned, &moving, &starts, &targets, 0.0),
        "eccentricities and edge lengths do not turn with the frame",
    );
    // The same cloud with one vertex moved is not settled, so the test above
    // is not passing on a check that always holds.
    let mut moved = turned.clone();
    moved[0] += 1.0;
    assert!(
        !super::is_settled_dim::<2>(&coords, &moved, &moving, &starts, &targets, 0.0),
        "a vertex that moved is a change in both quantities",
    );
}

#[test]
fn the_settling_test_ignores_isolated_vertices() {
    let coords: [f32; 10] = [0.0, 1.0, 2.0, -1.0, -0.5, 0.25, 1.5, 3.0, 0.0, 0.0];
    let mut previous = coords;
    previous[8] = 1e6;
    previous[9] = -1e6;
    let starts: [usize; 6] = [0, 1, 3, 5, 6, 6];
    let targets: [u32; 6] = [1, 0, 2, 1, 3, 2];
    let moving = Moving::Subset(vec![0, 1, 2, 3]);

    assert!(
        super::is_settled_dim::<2>(&coords, &previous, &moving, &starts, &targets, 0.0),
        "changes on isolated rows must not prevent settling",
    );
}

#[test]
fn an_isolated_vertex_takes_no_part_in_the_statistics() {
    // A 4×4 grid with one loose vertex added. The grid decides the whitening;
    // the loose vertex stays at the origin and takes no part in averaging,
    // whitening, or settling.
    let base = grid(4);
    let graph = Graph::new(17, base.edges().iter().copied());

    let mut base_rounds = 0;
    let base_embedding = Embedding::compute(
        &base,
        2,
        2,
        DEFAULT_MAX_ROUNDS,
        DEFAULT_PATIENCE,
        DEFAULT_TOLERANCE,
        &mut || {
            base_rounds += 1;
            false
        },
    );
    let mut rounds = 0;
    let embedding = Embedding::compute(
        &graph,
        2,
        2,
        DEFAULT_MAX_ROUNDS,
        DEFAULT_PATIENCE,
        DEFAULT_TOLERANCE,
        &mut || {
            rounds += 1;
            false
        },
    );

    assert_eq!(embedding.num_vertices(), 17);
    for vertex in 0..17 {
        assert!(
            embedding
                .coord(vertex)
                .iter()
                .all(|value| value.is_finite())
                && embedding.eccentricity(vertex).is_finite(),
            "vertex {vertex} overflowed: coord={:?}, ecc={} (ran {rounds} rounds vs base {base_rounds})",
            embedding.coord(vertex),
            embedding.eccentricity(vertex)
        );
    }
    assert!(
        rounds < DEFAULT_MAX_ROUNDS,
        "a grid with an isolated vertex must settle, ran {rounds} rounds (base: {base_rounds})"
    );
    assert_eq!(
        rounds, base_rounds,
        "an isolated vertex must not delay settling (ran {rounds} vs base {base_rounds})"
    );
    assert!(
        embedding
            .coord(16)
            .iter()
            .all(|value| value.to_bits() == 0.0f32.to_bits()),
        "isolated vertex must remain at exact +0.0, got {:?}",
        embedding.coord(16)
    );
    for vertex in 0..16 {
        assert_eq!(embedding.coord(vertex), base_embedding.coord(vertex));
    }
    let attached: Vec<u32> = (0..16).collect();
    assert_whitened(&covariance(&embedding, &attached), embedding.dim());
    assert_eq!(embedding.rank_weights(true).len(), 17);
}

#[test]
fn a_triangle_with_an_isolated_vertex_stays_finite_and_settles() {
    let base = Graph::new(3, [(0, 1), (1, 2), (0, 2)]);
    let graph = Graph::new(4, [(0, 1), (1, 2), (0, 2)]);

    let mut base_rounds = 0;
    let base_embedding = Embedding::compute(
        &base,
        2,
        1,
        DEFAULT_MAX_ROUNDS,
        DEFAULT_PATIENCE,
        DEFAULT_TOLERANCE,
        &mut || {
            base_rounds += 1;
            false
        },
    );
    let mut rounds = 0;
    let embedding = Embedding::compute(
        &graph,
        2,
        1,
        DEFAULT_MAX_ROUNDS,
        DEFAULT_PATIENCE,
        DEFAULT_TOLERANCE,
        &mut || {
            rounds += 1;
            false
        },
    );

    for vertex in 0..4 {
        assert!(
            embedding
                .coord(vertex)
                .iter()
                .all(|value| value.is_finite())
                && embedding.eccentricity(vertex).is_finite(),
            "vertex {vertex} overflowed: coord={:?}, ecc={} (ran {rounds} rounds vs base {base_rounds})",
            embedding.coord(vertex),
            embedding.eccentricity(vertex)
        );
    }
    assert!(
        rounds < DEFAULT_MAX_ROUNDS,
        "K_3 + isolate must settle early, ran {rounds} rounds (base: {base_rounds})"
    );
    assert_eq!(
        rounds, base_rounds,
        "K_3 + isolate ran {rounds} rounds vs base {base_rounds}"
    );
    assert!(
        embedding
            .coord(3)
            .iter()
            .all(|value| value.to_bits() == 0.0f32.to_bits()),
        "isolated vertex must remain at exact +0.0, got {:?}",
        embedding.coord(3)
    );
    for vertex in 0..3 {
        assert_eq!(embedding.coord(vertex), base_embedding.coord(vertex));
    }
    assert_eq!(embedding.eccentricity(3), 0.0);
    let weights = embedding.rank_weights(true);
    assert_eq!(weights.len(), 4);
    assert_eq!(weights[3], u32::MAX);
}

#[test]
fn a_triangle_with_an_isolated_vertex_in_high_dimension_stays_finite() {
    let base = Graph::new(3, [(0, 1), (1, 2), (0, 2)]);
    let graph = Graph::new(4, [(0, 1), (1, 2), (0, 2)]);

    let base_embedding = settle(&base, MAX_DIM, 1, DEFAULT_MAX_ROUNDS);
    let embedding = settle(&graph, MAX_DIM, 1, DEFAULT_MAX_ROUNDS);

    for vertex in 0..4 {
        assert!(
            embedding
                .coord(vertex)
                .iter()
                .all(|value| value.is_finite())
                && embedding.eccentricity(vertex).is_finite(),
            "vertex {vertex} overflowed: coord={:?}, ecc={}",
            embedding.coord(vertex),
            embedding.eccentricity(vertex)
        );
    }
    assert!(
        embedding
            .coord(3)
            .iter()
            .all(|value| value.to_bits() == 0.0f32.to_bits()),
        "isolated vertex must remain at exact +0.0, got {:?}",
        embedding.coord(3)
    );
    for vertex in 0..3 {
        assert_eq!(embedding.coord(vertex), base_embedding.coord(vertex));
    }
}

#[test]
fn an_isolated_vertex_in_any_position_stays_at_the_origin() {
    // Vertices 0 and 2 are isolated; vertices 1, 3, 4 form a triangle.
    let graph = Graph::new(5, [(1, 3), (3, 4), (1, 4)]);

    for &(dim, max_rounds) in &[(2, 0), (2, DEFAULT_MAX_ROUNDS), (4, 100)] {
        let mut rounds = 0;
        let embedding = Embedding::compute(
            &graph,
            dim,
            7,
            max_rounds,
            DEFAULT_PATIENCE,
            DEFAULT_TOLERANCE,
            &mut || {
                rounds += 1;
                false
            },
        );
        for vertex in 0..5 {
            assert!(
                embedding
                    .coord(vertex)
                    .iter()
                    .all(|value| value.is_finite())
                    && embedding.eccentricity(vertex).is_finite(),
                "dim={dim}, max_rounds={max_rounds}, vertex {vertex} non-finite: {:?}",
                embedding.coord(vertex)
            );
        }
        for isolated in [0u32, 2u32] {
            assert!(
                embedding
                    .coord(isolated)
                    .iter()
                    .all(|value| value.to_bits() == 0.0f32.to_bits()),
                "dim={dim}, max_rounds={max_rounds}, isolated vertex {isolated} moved: {:?}",
                embedding.coord(isolated)
            );
        }
        if dim == 2 && max_rounds == DEFAULT_MAX_ROUNDS {
            assert!(
                rounds < DEFAULT_MAX_ROUNDS,
                "triangle with leading/middle isolates must settle, ran {rounds} rounds"
            );
            assert_whitened(&covariance(&embedding, &[1, 3, 4]), 2);
        }
    }
}

#[test]
fn empty_and_edgeless_graphs_produce_zero_coordinates() {
    let empty = Graph::new(0, []);
    let mut stop_calls = 0;
    let emb_empty = Embedding::compute(
        &empty,
        0,
        5,
        DEFAULT_MAX_ROUNDS,
        DEFAULT_PATIENCE,
        DEFAULT_TOLERANCE,
        &mut || {
            stop_calls += 1;
            false
        },
    );
    assert_eq!(emb_empty.num_vertices(), 0);
    assert_eq!(emb_empty.dim(), 1, "dim = 0 must clamp to 1");
    assert_eq!(stop_calls, 0);
    assert!(emb_empty.rank_weights(true).is_empty());
    assert!(emb_empty.rank_weights(false).is_empty());

    let single = Graph::new(1, []);
    let emb_single = settle(&single, MAX_DIM + 5, 5, DEFAULT_MAX_ROUNDS);
    assert_eq!(emb_single.num_vertices(), 1);
    assert_eq!(emb_single.dim(), MAX_DIM, "dim > MAX_DIM must clamp");
    assert!(
        emb_single
            .coord(0)
            .iter()
            .all(|value| value.to_bits() == 0.0f32.to_bits())
    );
    assert_eq!(emb_single.eccentricity(0), 0.0);
    assert_eq!(emb_single.rank_weights(true), vec![0]);
    assert_eq!(emb_single.rank_weights(false), vec![0]);

    let edgeless = Graph::new(5, []);
    let emb_edgeless = Embedding::compute(
        &edgeless,
        3,
        9,
        DEFAULT_MAX_ROUNDS,
        DEFAULT_PATIENCE,
        DEFAULT_TOLERANCE,
        &mut || {
            stop_calls += 1;
            false
        },
    );
    assert_eq!(stop_calls, 0);
    assert_eq!(emb_edgeless.num_vertices(), 5);
    for vertex in 0..5 {
        assert!(
            emb_edgeless
                .coord(vertex)
                .iter()
                .all(|value| value.to_bits() == 0.0f32.to_bits()),
            "edgeless vertex {vertex} should sit at exact +0.0, got {:?}",
            emb_edgeless.coord(vertex)
        );
        assert_eq!(emb_edgeless.eccentricity(vertex), 0.0);
    }
    let weights_periph = emb_edgeless.rank_weights(true);
    let weights_central = emb_edgeless.rank_weights(false);
    assert_eq!(weights_periph.len(), 5);
    assert_eq!(weights_periph, weights_central);
    assert!(weights_periph.windows(2).all(|pair| pair[0] < pair[1]));
}

#[test]
fn compute_on_matches_compute_bits_and_meter_units_for_all_and_subset_moving() {
    use crate::adjacency::Adjacency;

    let connected = grid(4);
    let with_isolate = Graph::new(17, connected.edges().iter().copied());
    for graph in [connected, with_isolate] {
        let adj = Adjacency::of(&graph);
        let before_compute = crate::meter::units_spent();
        let via_compute = Embedding::compute(
            &graph,
            3,
            11,
            DEFAULT_MAX_ROUNDS,
            DEFAULT_PATIENCE,
            DEFAULT_TOLERANCE,
            &mut || false,
        );
        let compute_units = crate::meter::units_spent() - before_compute;

        let before_on = crate::meter::units_spent();
        let via_on = Embedding::compute_on(
            &adj,
            3,
            11,
            DEFAULT_MAX_ROUNDS,
            DEFAULT_PATIENCE,
            DEFAULT_TOLERANCE,
            &mut || false,
        );
        let on_units = crate::meter::units_spent() - before_on;

        assert_eq!(via_compute, via_on);
        assert_eq!(compute_units, on_units);
    }
}

#[test]
fn patience_zero_matches_patience_one_and_max_rounds_zero_skips_loop() {
    let graph = grid(4);

    let mut rounds_zero = 0usize;
    let emb_zero = Embedding::compute(
        &graph,
        2,
        5,
        DEFAULT_MAX_ROUNDS,
        0,
        DEFAULT_TOLERANCE,
        &mut || {
            rounds_zero += 1;
            false
        },
    );
    let mut rounds_one = 0usize;
    let emb_one = Embedding::compute(
        &graph,
        2,
        5,
        DEFAULT_MAX_ROUNDS,
        1,
        DEFAULT_TOLERANCE,
        &mut || {
            rounds_one += 1;
            false
        },
    );
    assert_eq!(emb_zero, emb_one);
    assert_eq!(rounds_zero, rounds_one);
    assert!(rounds_zero > 0);

    // max_rounds == 0 skips all averaging/whitening rounds and keeps isolates at exact +0.0.
    let with_isolate = Graph::new(17, graph.edges().iter().copied());
    let mut stop_calls = 0usize;
    let before = crate::meter::units_spent();
    let emb_no_rounds = Embedding::compute(
        &with_isolate,
        2,
        5,
        0,
        DEFAULT_PATIENCE,
        DEFAULT_TOLERANCE,
        &mut || {
            stop_calls += 1;
            false
        },
    );
    let spent = crate::meter::units_spent() - before;
    assert_eq!(stop_calls, 0);
    assert_eq!(
        spent,
        (with_isolate.num_vertices() as usize + with_isolate.edges().len() * 2) as u64
    );
    assert!(
        emb_no_rounds
            .coord(16)
            .iter()
            .all(|v| v.to_bits() == 0.0f32.to_bits())
    );
    for v in 0..16u32 {
        assert!(
            emb_no_rounds
                .coord(v)
                .iter()
                .all(|&x| (0.0..1.0).contains(&x))
        );
    }
}

#[test]
fn disconnected_graphs_produce_finite_deterministic_embeddings() {
    let mut edges = grid(3).edges().to_vec();
    edges.extend(grid(3).edges().iter().map(|&(u, v)| (u + 9, v + 9)));
    // Two disjoint 3x3 grids (18 vertices) plus one isolated vertex 18.
    let graph = Graph::new(19, edges);

    let first = settle(&graph, 3, 7, DEFAULT_MAX_ROUNDS);
    let second = settle(&graph, 3, 7, DEFAULT_MAX_ROUNDS);
    assert_eq!(first, second);
    for v in 0..18u32 {
        assert!(first.coord(v).iter().all(|x| x.is_finite()));
    }
    assert!(
        first
            .coord(18)
            .iter()
            .all(|x| x.to_bits() == 0.0f32.to_bits())
    );
    let weights = first.rank_weights(true);
    assert_eq!(weights.len(), 19);
}
