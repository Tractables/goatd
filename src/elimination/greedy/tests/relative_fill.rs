use crate::elimination::execution::{ElimExit, ElimSink, ElimStop};
use crate::elimination::graph::EliminationGraph;
use crate::elimination::greedy::bucket_map::{
    BucketMap, BucketStorage, PriorityBuckets, uniform_sampling_mass,
};
use crate::elimination::greedy::fill_affected::FillAffected;
use crate::elimination::greedy::fill_count::FillScratch;
use crate::elimination::greedy::min_fill::eliminate_min_fill;
use crate::elimination::greedy::sampling::SampleScratch;
use crate::elimination::greedy::sampling::{
    FillPriority, RELATIVE_FILL_SCALE, SampleDraw, SampleSeed, eliminate_sampled_relative_fill,
    fill_of, seed_bucket, set_fill_and_bucket, update_neighbours,
};

fn check_order<const RELATIVE: bool>(edges: &[(u32, u32)], salt: &[u32]) -> Vec<u32> {
    let n = salt.len();
    let mut graph = EliminationGraph::from_edges(n as u32, edges);
    let mut bags = Vec::new();
    let mut rank = Vec::new();
    eliminate_min_fill::<RELATIVE>(
        &mut graph,
        salt,
        ElimSink::new(&mut bags, &mut rank, 0),
        ElimStop::default(),
    );
    assert_eq!(bags.len(), n);
    let mut adjacent = vec![vec![false; n]; n];
    let mut active = vec![true; n];
    for &(u, v) in edges {
        adjacent[u as usize][v as usize] = true;
        adjacent[v as usize][u as usize] = true;
    }
    for bag in &bags {
        let scores: Vec<_> = (0..n)
            .filter(|&v| active[v])
            .map(|v| {
                let neighbours: Vec<_> = (0..n).filter(|&u| active[u] && adjacent[v][u]).collect();
                let mut fill = 0u128;
                for (i, &u) in neighbours.iter().enumerate() {
                    for &w in &neighbours[i + 1..] {
                        fill += u128::from(!adjacent[u][w]);
                    }
                }
                (v, fill, neighbours.len())
            })
            .collect();
        let expected = scores
            .iter()
            .min_by(|&&(v, f, d), &&(w, g, e)| {
                let primary = if RELATIVE {
                    (f * e.max(1) as u128).cmp(&(g * d.max(1) as u128))
                } else {
                    f.cmp(&g)
                };
                primary.then_with(|| (d, salt[v], v).cmp(&(e, salt[w], w)))
            })
            .unwrap()
            .0;
        assert_eq!(
            bag[0] as usize, expected,
            "relative={RELATIVE}, edges={edges:?}"
        );
        let v = expected;
        let neighbours: Vec<_> = (0..n).filter(|&u| active[u] && adjacent[v][u]).collect();
        assert_eq!(bag.len(), neighbours.len() + 1);
        for &u in &neighbours {
            assert!(bag.contains(&(u as u32)));
            for &w in &neighbours {
                if u != w {
                    adjacent[u][w] = true;
                }
            }
        }
        active[v] = false;
    }
    bags.iter().map(|bag| bag[0]).collect()
}

#[test]
fn relative_fill_and_ordinary_fill_match_exact_six_vertex_oracles() {
    let all: Vec<_> = (0..6)
        .flat_map(|u| (u + 1..6).map(move |v| (u, v)))
        .collect();
    let mut different = 0;
    for mask in 0..1u32 << all.len() {
        let edges: Vec<_> = all
            .iter()
            .enumerate()
            .filter_map(|(i, &edge)| (mask & (1 << i) != 0).then_some(edge))
            .collect();
        let salt = [7, 2, 2, 9, 0, 3];
        let ordinary = check_order::<false>(&edges, &salt);
        let relative = check_order::<true>(&edges, &salt);
        different += usize::from(ordinary != relative);
    }
    assert!(
        different > 0,
        "relative ranking must make different choices"
    );
    println!("relative fill changes {different} of 32768 exact six-vertex orders");
}

#[test]
fn relative_fill_handles_empty_and_expired_searches() {
    assert!(check_order::<true>(&[], &[]).is_empty());
    let mut graph = EliminationGraph::from_edges(4, &[(0, 1), (1, 2), (2, 3), (3, 0)]);
    let mut bags = Vec::new();
    let mut rank = Vec::new();
    let exit = eliminate_min_fill::<true>(
        &mut graph,
        &[0; 4],
        ElimSink::new(&mut bags, &mut rank, 0),
        ElimStop {
            hard_deadline: Some(crate::meter::now()),
            ..ElimStop::default()
        },
    );
    assert!(matches!(
        exit,
        crate::elimination::execution::ElimExit::DeadlineReached(_)
    ));
    assert!(bags.is_empty());
}

#[test]
fn relative_fill_priority_preserves_exact_simpliciality_and_dense_slot_range() {
    let priority = FillPriority::Relative {
        scale: RELATIVE_FILL_SCALE,
    };
    assert!(priority.tracks_fill_separately());

    for degree in [0u64, 1, 2, 16, 17, 100, 1_000] {
        assert_eq!(priority.key(0, degree), 0, "simplicial at degree {degree}");
    }
    // Positive fill stays strictly above key 0 even when fill * scale < degree.
    for (fill, degree) in [(1u64, 17u64), (1, 100), (1, 1_000), (5, 100)] {
        assert!(
            priority.key(fill, degree) > 0,
            "non-simplicial (fill={fill}, degree={degree}) must not collide with key 0"
        );
    }
    // Monotonicity in fill / degree.
    let pairs = [
        (0u64, 5u64),
        (1, 20),
        (1, 16),
        (1, 15),
        (2, 16),
        (3, 10),
        (10, 20),
        (10, 10),
    ];
    for window in pairs.windows(2) {
        let (f1, d1) = window[0];
        let (f2, d2) = window[1];
        assert!(f1 * d2 <= f2 * d1);
        assert!(priority.key(f1, d1) <= priority.key(f2, d2));
    }
    // Worst-case key at degree <= 1000 fits well inside dense PriorityBuckets slots.
    for d in [10u64, 100, 500, 1_000] {
        let max_fill = d * (d - 1) / 2;
        let max_key = priority.key(max_fill, d);
        let dense = PriorityBuckets::dense_keys_for(d as usize + 1) as u64;
        assert!(
            max_key < dense,
            "degree {d}: max relative-fill key {max_key} exceeded dense slots {dense}"
        );
    }
}

/// Step-by-step full-graph oracle for `FillPriority::Relative`: after every
/// simplicial and non-simplicial elimination (up to `max_steps`), every active
/// vertex's cached fill and bucket key must match a fresh recount from `graph`.
fn assert_relative_bucket_keys_stay_exact(
    n: u32,
    edges: &[(u32, u32)],
    bitset: bool,
    seed: u64,
    max_steps: usize,
) {
    let mut graph = EliminationGraph::from_edges(n, edges);
    if bitset && graph.bitset_words == 0 {
        graph.promote_bitset();
    }
    assert_eq!(graph.bitset_words > 0, bitset, "graph mode");
    let n = n as usize;
    let weights: Vec<u32> = (0..n).map(|i| 1 + (i as u32 % 4)).collect();
    let priority = FillPriority::Relative {
        scale: RELATIVE_FILL_SCALE,
    };
    let mut storage = BucketStorage::new();
    let mut buckets =
        BucketMap::with_weights(&mut storage, &weights, uniform_sampling_mass(&weights));
    let mut fill_scratch = FillScratch::new(n);
    let mut affected = FillAffected::new(n);
    let mut fill_store = vec![0u64; n];
    let mut fills: Option<&mut [u64]> = Some(fill_store.as_mut_slice());
    for v in 0..n as u32 {
        seed_bucket(
            &graph,
            v,
            None,
            &mut fill_scratch,
            &mut fills,
            &mut buckets,
            priority,
        );
    }

    let mut rng = crate::rng::Xorshift64::from_state(seed);
    let mut live_nbrs = Vec::new();
    let mut simplicial_steps = 0usize;
    let mut fill_steps = 0usize;
    let mut steps = 0usize;

    while buckets.minimum().is_some() && steps < max_steps {
        steps += 1;
        let v = buckets.sample_min_band(0, &mut rng).unwrap();
        let sampled_fill = fill_of(v, fills.as_deref(), &buckets);
        assert_eq!(
            buckets.key_of(v),
            Some(priority.key(sampled_fill, graph.degree(v) as u64))
        );
        buckets.remove_vertex(v);
        live_nbrs.clear();
        graph.collect_live_nbrs_into(v, &mut live_nbrs);
        if sampled_fill == 0 {
            simplicial_steps += 1;
            affected.prepare(&graph, v, &live_nbrs, false, None);
            graph.remove_without_fill_nbrs(v, &live_nbrs);
            update_neighbours(
                &mut affected,
                &graph,
                &live_nbrs,
                &mut buckets,
                &mut fills,
                priority,
            );
        } else {
            fill_steps += 1;
            assert!(affected.prepare(&graph, v, &live_nbrs, true, None));
            graph.eliminate_prepared(v, &live_nbrs, &affected.fill_edges());
            while let Some((u, delta)) = affected.pop_delta(&graph) {
                let old_fill = fill_of(u, fills.as_deref(), &buckets);
                set_fill_and_bucket(
                    u,
                    old_fill - delta,
                    &graph,
                    &mut fills,
                    &mut buckets,
                    priority,
                );
            }
            update_neighbours(
                &mut affected,
                &graph,
                &live_nbrs,
                &mut buckets,
                &mut fills,
                priority,
            );
        }

        let mut expected_min: Option<u64> = None;
        for u in 0..n as u32 {
            if !graph.active[u as usize] {
                assert_eq!(buckets.key_of(u), None);
                continue;
            }
            let exact_fill = fill_scratch.fill_count_of(&graph, u);
            let exact_deg = graph.degree(u) as u64;
            let exact_key = priority.key(exact_fill, exact_deg);
            assert_eq!(
                fills.as_deref().unwrap()[u as usize],
                exact_fill,
                "fill drift at vertex {u} after eliminating {v} (bitset={bitset})"
            );
            assert_eq!(
                buckets.key_of(u),
                Some(exact_key),
                "bucket key drift at vertex {u} (fill={exact_fill}, deg={exact_deg}) after eliminating {v} (bitset={bitset})"
            );
            expected_min = Some(expected_min.map_or(exact_key, |m| m.min(exact_key)));
        }
        assert_eq!(
            buckets.minimum(),
            expected_min,
            "minimum key drift after eliminating {v} (bitset={bitset})"
        );
    }
    assert!(simplicial_steps > 0, "must exercise simplicial branch");
    assert!(
        fill_steps > 0 || edges.is_empty(),
        "must exercise non-simplicial branch on cyclic graphs"
    );
}

#[test]
fn sampled_relative_fill_keeps_bucket_keys_exact_across_simplicial_and_fill_steps() {
    // Crafted graph (bitset mode) with a simplicial vertex (0, connected to
    // clique {1, 2}) whose removal drops deg(1) from 5 to 4 while 1 retains
    // positive fill, plus a 5-cycle and cross chords for 2-hop fill deltas.
    let crafted = [
        (0, 1),
        (0, 2),
        (1, 2),
        (1, 3),
        (1, 4),
        (1, 5),
        (2, 6),
        (3, 4),
        (4, 5),
        (5, 6),
        (6, 7),
        (7, 3),
        (3, 8),
        (5, 8),
        (7, 8),
    ];
    assert_relative_bucket_keys_stay_exact(9, &crafted, true, 11, 9);

    // Dense random graph with a high-degree hub (deg > 20, exercising
    // 0 < fill * scale < degree) and a simplicial pendant clique (bitset mode).
    let mut rng = crate::rng::Xorshift64::from_state(0x5eed_cafe);
    let mut dense_edges = Vec::new();
    for leaf in 1..25u32 {
        dense_edges.push((0, leaf));
    }
    for _ in 0..110 {
        let u = rng.next_u32() % 40;
        let v = rng.next_u32() % 40;
        if u != v {
            dense_edges.push((u.min(v), u.max(v)));
        }
    }
    dense_edges.push((40, 0));
    dense_edges.push((40, 1));
    assert_relative_bucket_keys_stay_exact(41, &dense_edges, true, 23, 41);

    // Sparse graph above BITSET_THRESH so it starts in row mode: verify both
    // row mode and promoted bitset mode across simplicial and fill steps.
    let n_sparse = 540u32;
    let mut sparse_edges = Vec::new();
    for leaf in 1..24u32 {
        sparse_edges.push((0, leaf));
    }
    // Simplicial pendant attached to the hub and one neighbour.
    sparse_edges.push((539, 0));
    sparse_edges.push((539, 1));
    for v in 0..538u32 {
        sparse_edges.push((v, (v + 1) % 538));
        sparse_edges.push((v, (v + 7) % 538));
    }
    for bitset in [false, true] {
        assert_relative_bucket_keys_stay_exact(n_sparse, &sparse_edges, bitset, 31, 60);
    }
}

fn assert_sampled_relative_fill_matches_oracle(
    n: u32,
    edges: &[(u32, u32)],
    bitset: bool,
    band: u64,
    uniform: bool,
) {
    let priority = FillPriority::Relative {
        scale: RELATIVE_FILL_SCALE,
    };
    let mut graph = EliminationGraph::from_edges(n, edges);
    if bitset && graph.bitset_words == 0 {
        graph.promote_bitset();
    }
    assert_eq!(graph.bitset_words > 0, bitset, "initial graph mode");
    let weights: Vec<u32> = if uniform {
        vec![1; n as usize]
    } else {
        (0..n).map(|i| 1 + (i % 7)).collect()
    };
    let mut bags = Vec::new();
    let mut rank = Vec::new();
    let exit = eliminate_sampled_relative_fill(
        &mut graph,
        SampleDraw {
            weights: &weights,
            band,
            seed: 99,
        },
        ElimSink::new(&mut bags, &mut rank, 0),
        ElimStop::default(),
        SampleSeed::default(),
        &mut SampleScratch::new(),
    );
    assert_eq!(exit, ElimExit::Complete);
    assert_eq!(bags.len(), n as usize);

    let mut reference = EliminationGraph::from_edges(n, edges);
    let mut scratch = FillScratch::new(n as usize);
    for (step, bag) in bags.iter().enumerate() {
        let selected = bag[0];
        let mut expected_nbrs = reference.live_neighbours(selected);
        expected_nbrs.sort_unstable();
        let mut recorded_nbrs = bag[1..].to_vec();
        recorded_nbrs.sort_unstable();
        assert_eq!(recorded_nbrs, expected_nbrs, "step {step} bag mismatch");

        let selected_fill = scratch.fill_count_of(&reference, selected);
        let selected_key = priority.key(selected_fill, reference.degree(selected) as u64);
        let minimum_key = (0..n)
            .filter(|&v| reference.active[v as usize])
            .map(|v| {
                priority.key(
                    scratch.fill_count_of(&reference, v),
                    reference.degree(v) as u64,
                )
            })
            .min()
            .unwrap();
        assert!(
            selected_key <= minimum_key + band,
            "step {step} (bitset={bitset}, band={band}): key {selected_key} > min {minimum_key} + {band}"
        );
        if band == 0 && minimum_key == 0 {
            assert_eq!(
                selected_fill, 0,
                "step {step}: band=0 with simplicial vertex available must pick fill=0"
            );
        }
        reference.eliminate(selected);
    }
}

#[test]
fn sampled_relative_fill_matches_oracle_across_row_bitset_and_bands() {
    // Disconnected + isolated graph in bitset mode.
    let mut rng = crate::rng::Xorshift64::from_state(0x1234_5678);
    let mut small_edges = Vec::new();
    for offset in [0u32, 18] {
        for i in 0..17u32 {
            small_edges.push((offset + i, offset + (i + 1) % 17));
            small_edges.push((offset + i, offset + (i + 3) % 17));
        }
        for _ in 0..20 {
            let u = offset + rng.next_u32() % 17;
            let v = offset + rng.next_u32() % 17;
            if u != v {
                small_edges.push((u.min(v), u.max(v)));
            }
        }
    }
    for (band, uniform) in [(0u64, true), (0, false), (3, true), (3, false)] {
        assert_sampled_relative_fill_matches_oracle(36, &small_edges, true, band, uniform);
    }

    // Disconnected + isolated sparse graph above BITSET_THRESH in row mode.
    let mut sparse_edges = Vec::new();
    for offset in [0u32, 270] {
        for i in 0..265u32 {
            sparse_edges.push((offset + i, offset + (i + 1) % 265));
            if i % 5 == 0 {
                sparse_edges.push((offset + i, offset + (i + 4) % 265));
            }
        }
    }
    for (band, uniform) in [(0u64, true), (3, false)] {
        assert_sampled_relative_fill_matches_oracle(540, &sparse_edges, false, band, uniform);
    }
}
