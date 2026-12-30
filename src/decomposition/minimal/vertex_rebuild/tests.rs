use super::*;
use crate::elimination::{Order, decompose};

fn completed(graph: &Graph, tree: &TreeDecomposition) -> SharedCompletion {
    let mut shared = SharedCompletion::new(graph);
    shared.complete(tree);
    shared
}

#[test]
fn every_vertex_of_every_five_vertex_graph_can_be_rebuilt() {
    let pairs: Vec<_> = (0..5)
        .flat_map(|u| (u + 1..5).map(move |v| (u, v)))
        .collect();
    let mut checked = 0;
    for mask in 0..(1usize << pairs.len()) {
        let graph = Graph::new(
            5,
            pairs
                .iter()
                .enumerate()
                .filter(|(i, _)| mask & (1 << i) != 0)
                .map(|(_, &edge)| edge),
        );
        for seed in [
            decompose(&graph, Order::MinFill, 0, None).unwrap(),
            TreeDecomposition::new(&graph, [vec![0, 1, 2, 3, 4]], []).unwrap(),
        ] {
            for vertex in 0..5 {
                let candidate = std::panic::catch_unwind(|| {
                    rebuild(
                        &graph,
                        &crate::adjacency::lists(&graph)[vertex as usize],
                        &mut completed(&graph, &seed),
                        &seed,
                        vertex,
                        Instant::now() + Duration::from_secs(1),
                    )
                })
                .unwrap_or_else(|_| {
                    panic!(
                        "mask={mask} vertex={vertex} graph={:?} seed={}",
                        graph.edges(),
                        seed.to_td()
                    )
                });
                if let Some(next) = candidate {
                    next.validate(&graph).unwrap();
                    checked += 1;
                }
            }
        }
    }
    assert_eq!(checked, 9600);
}

#[test]
fn reinsertion_connects_disjoint_neighbour_occurrences() {
    let graph = Graph::new(4, [(0, 1), (1, 2), (2, 3)]);
    let tree = TreeDecomposition::new(
        &graph,
        [vec![0, 1], vec![1, 2], vec![2, 3]],
        [(0, 1), (1, 2)],
    )
    .unwrap();
    assert_eq!(support(&tree, &[true, false, false, true]), vec![true; 3]);
    assert_eq!(
        support(&tree, &[false, true, false, false]),
        vec![true, false, false]
    );
}

#[test]
fn an_expired_budget_retains_the_compacted_seed() {
    let graph = Graph::new(4, [(0, 1), (1, 2), (2, 3), (3, 0)]);
    let tree = decompose(&graph, Order::MinFill, 0, None).unwrap();
    let (next, stats) = improve(&graph, &tree, Instant::now()).unwrap();
    assert_eq!(next.to_td(), compact(tree).to_td());
    assert_eq!(stats.tried, 0);
}

#[test]
fn an_articulation_vertex_joins_the_residual_forest_on_reinsertion() {
    let graph = Graph::new(3, [(0, 1), (1, 2)]);
    // Removing the middle vertex leaves a filled edge that minimalization
    // deletes, producing two separate bag trees.
    let tree = TreeDecomposition::new(&graph, [vec![0, 1, 2]], []).unwrap();
    let rebuilt = rebuild(
        &graph,
        &crate::adjacency::lists(&graph)[1],
        &mut completed(&graph, &tree),
        &tree,
        1,
        Instant::now() + Duration::from_secs(1),
    )
    .unwrap();
    rebuilt.validate(&graph).unwrap();
    assert_eq!(rebuilt.treewidth(), 1);
}

#[test]
fn vertex_reconstruction_escapes_a_minimal_triangulation() {
    let graph = Graph::new(5, (0..2).flat_map(|u| (2..5).map(move |v| (u, v))));
    let tree =
        TreeDecomposition::new(&graph, [vec![0, 2, 3, 4], vec![1, 2, 3, 4]], [(0, 1)]).unwrap();
    // Completing the three-vertex side is minimal: removing any of its
    // fill edges leaves a chordless cycle through vertices 0 and 1.
    let mut filled = super::super::completion(&tree, 5, None).unwrap();
    let original = super::super::Rows::of(&graph);
    assert_eq!(
        super::super::minimalize(
            &mut filled,
            graph.edges().len(),
            &original,
            |vertex| vertex,
            &mut super::super::NoWitnesses,
            &mut super::super::Scratch::default(),
            None
        ),
        0
    );
    assert_eq!(tree.treewidth(), 3);
    let (next, stats) = improve_trusted(&graph, &tree, Instant::now() + Duration::from_secs(1));
    next.validate(&graph).unwrap();
    assert_eq!(next.treewidth(), 2);
    assert!(stats.improved > 0);
}

#[test]
fn connecting_bags_avoid_private_vertices_of_a_large_bag() {
    let graph = Graph::new(
        5,
        (1..5)
            .flat_map(|a| (a + 1..5).map(move |b| (a, b)))
            .chain([(0, 1), (0, 2)]),
    );
    let seed = TreeDecomposition::new(&graph, [vec![0, 1, 2, 3, 4]], []).unwrap();
    let direct = rebuild(
        &graph,
        &crate::adjacency::lists(&graph)[0],
        &mut completed(&graph, &seed),
        &seed,
        0,
        Instant::now() + Duration::from_secs(1),
    )
    .unwrap();
    direct.validate(&graph).unwrap();
    assert_eq!(direct.treewidth(), 3);
    assert_eq!(direct.bags().len(), 2);
    let filled = super::super::completion(&direct, 5, None).unwrap();
    assert!(!filled.contains(0, 3));
    assert!(!filled.contains(0, 4));
    assert_eq!(
        quality(&direct),
        quality(
            &TreeDecomposition::new(&graph, [vec![1, 2, 3, 4], vec![0, 1, 2]], [(0, 1)]).unwrap()
        )
    );
}

#[test]
fn connecting_bags_join_the_needed_components_of_a_residual_forest() {
    let graph = Graph::new(4, [(0, 1), (1, 2)]);
    let seed = TreeDecomposition::new(&graph, [vec![0, 1, 2], vec![3]], []).unwrap();
    let direct = rebuild(
        &graph,
        &crate::adjacency::lists(&graph)[1],
        &mut completed(&graph, &seed),
        &seed,
        1,
        Instant::now() + Duration::from_secs(1),
    )
    .unwrap();
    direct.validate(&graph).unwrap();
    assert_eq!(direct.treewidth(), 1);
    assert_eq!(direct.bags().len(), 3);
}

#[test]
fn expired_direct_search_retains_the_seed() {
    let graph = Graph::new(4, [(0, 1), (1, 2), (2, 3), (3, 0)]);
    let seed = decompose(&graph, Order::MinFill, 0, None).unwrap();
    let (next, stats) = improve_trusted(&graph, &seed, Instant::now());
    assert_eq!(next.to_td(), compact(seed).to_td());
    assert_eq!(stats.tried, 0);
}

#[test]
fn mass_comparison_is_exact_across_limbs_and_bag_orders() {
    let graph = Graph::new(130, []);
    let mut bags = vec![(0..130).collect::<Vec<u32>>()];
    bags.extend((0..64).map(|_| (0..64).collect::<Vec<u32>>()));
    let edges: Vec<_> = (1..bags.len()).map(|i| (0, i)).collect();
    let tree = TreeDecomposition::new_trusted(&graph, bags.clone(), edges.clone()).unwrap();
    bags[1].push(64);
    let larger = TreeDecomposition::new_trusted(&graph, bags, edges).unwrap();
    assert!(quality(&tree) < quality(&larger));
    assert_eq!(quality(&tree).2, vec![4, 64, 0]);
}

#[test]
fn redundant_elimination_bags_do_not_distort_the_search_objective() {
    let graph = Graph::new(
        11,
        [
            (0, 2),
            (0, 6),
            (0, 7),
            (0, 8),
            (0, 9),
            (0, 10),
            (1, 4),
            (1, 7),
            (2, 3),
            (2, 6),
            (2, 7),
            (3, 7),
            (3, 9),
            (3, 10),
            (6, 9),
            (7, 9),
            (7, 10),
            (8, 9),
        ],
    );
    let tree = decompose(&graph, Order::MinFill, 0, None).unwrap();
    let compact = tree.subsumed_bag_compaction().apply(tree.clone());
    assert_eq!(quality(&compact), (4, 1, vec![82]));
    let (next, _) = improve(&graph, &tree, Instant::now() + Duration::from_secs(1)).unwrap();
    next.validate(&graph).unwrap();
    assert!(quality(&next) <= quality(&compact));
    assert_eq!(
        next.total_bag_size(),
        next.subsumed_bag_compaction().total_bag_size()
    );
}

#[test]
fn mass_uses_one_bag_for_a_chain_of_equal_bags() {
    let graph = Graph::new(2, [(0, 1)]);
    let seed = TreeDecomposition::new(&graph, vec![vec![0, 1]; 3], [(0, 2), (2, 1)]).unwrap();
    let (next, _) = improve(&graph, &seed, Instant::now()).unwrap();
    next.validate(&graph).unwrap();
    assert_eq!(next.bags().len(), 1);
    assert_eq!(quality(&next), (1, 1, vec![4]));
}

fn random_graph(vertices: u32, numerator: u32, seed: u64) -> Graph {
    let mut rng = crate::rng::search_stream(seed);
    let mut edges = Vec::new();
    for left in 0..vertices {
        for right in left + 1..vertices {
            if rng.next_u32() % 16 < numerator {
                edges.push((left, right));
            }
        }
    }
    Graph::new(vertices, edges)
}

fn rect_grid(rows: u32, cols: u32) -> Graph {
    Graph::new(
        rows * cols,
        (0..rows * cols).flat_map(|v| {
            [
                (v % cols + 1 < cols).then_some((v, v + 1)),
                (v / cols + 1 < rows).then_some((v, v + cols)),
            ]
            .into_iter()
            .flatten()
        }),
    )
}

/// Reusing one [`SharedCompletion`] across every vertex rebuild (and across
/// successive rounds) must produce the exact same rebuilt decompositions,
/// witness pairs, and meter charges as rebuilding without witnesses.
#[test]
fn rebuild_witnesses_match_no_witnesses_across_reused_shared_completion() {
    let cases = [
        (random_graph(10, 6, 1), true),
        (random_graph(12, 4, 2), true),
        (random_graph(20, 3, 3), false),
        (rect_grid(8, 9), false),
    ];
    let mut total_recorded_witnesses = 0usize;

    for (graph, include_clique_seed) in cases {
        let adjacency = crate::adjacency::lists(&graph);
        let original = super::super::Rows::of(&graph);
        let mut shared = SharedCompletion::new(&graph);

        let mut seeds = vec![
            compact(decompose(&graph, Order::MinDegree, 0, None).unwrap()),
            compact(decompose(&graph, Order::MinFill, 0, None).unwrap()),
        ];
        if include_clique_seed {
            seeds.push(
                TreeDecomposition::new(&graph, [(0..graph.num_vertices()).collect::<Vec<_>>()], [])
                    .unwrap(),
            );
        }

        for seed in seeds {
            shared.complete(&seed);

            for vertex in 0..graph.num_vertices() {
                if adjacency[vertex as usize].is_empty() {
                    continue;
                }
                let small = compact(
                    crate::decomposition::ops::project_dropping_vertex(&seed, vertex).unwrap(),
                );
                let remaining_edges = graph.edges().len() - adjacency[vertex as usize].len();

                let guard = crate::meter::arm(Instant::now());
                let start_with = crate::meter::units_spent();
                let with_witnesses =
                    rebuild_candidate(&small, &mut shared, vertex, remaining_edges, None);
                let spent_with = crate::meter::units_spent() - start_with;
                drop(guard);

                let guard = crate::meter::arm(Instant::now());
                let start_without = crate::meter::units_spent();
                let vertices = small.num_vertices() as usize;
                let without_witnesses =
                    super::super::completion(&small, vertices, None).and_then(|filled| {
                        let mut work = super::super::Workspace {
                            completion: filled,
                            scratch: super::super::Scratch::default(),
                        };
                        let raise = |v: usize| v + usize::from(v >= vertex as usize);
                        super::super::refine_completion(
                            &mut work,
                            vertices,
                            remaining_edges,
                            &original,
                            raise,
                            &mut super::super::NoWitnesses,
                            None,
                        )
                    });
                let spent_without = crate::meter::units_spent() - start_without;
                drop(guard);

                assert_eq!(
                    with_witnesses,
                    without_witnesses,
                    "rebuilt candidate diverged at n={} vertex={vertex}",
                    graph.num_vertices()
                );
                assert_eq!(
                    spent_with,
                    spent_without,
                    "meter units diverged at n={} vertex={vertex}",
                    graph.num_vertices()
                );
            }

            // Every cached witness in FillWitnesses must describe a genuine
            // non-adjacent pair in the common neighbourhood of its fill edge
            // and agree with a direct clique check on the round's completion.
            let mut common = Vec::new();
            for left in 0..graph.num_vertices() as usize {
                let start = shared.witnesses.starts[left];
                let end = shared.witnesses.starts[left + 1];
                for slot in start..end {
                    let pair = shared.witnesses.pairs[slot];
                    let recorded_size = shared.witnesses.sizes[slot];
                    if pair == super::super::NO_PAIR {
                        continue;
                    }
                    total_recorded_witnesses += 1;
                    let right = shared.witnesses.others[slot] as usize;
                    let (a, b) = (pair.0 as usize, pair.1 as usize);
                    let (expected_size, witness) = super::super::common_neighbourhood_is_clique(
                        &shared.completion,
                        left,
                        right,
                        &mut common,
                        None,
                    );
                    assert_eq!(u64::from(recorded_size), expected_size);
                    assert!(witness.is_some());
                    assert!(common.binary_search(&pair.0).is_ok());
                    assert!(common.binary_search(&pair.1).is_ok());
                    assert!(!shared.completion.contains(a, b));
                }
            }
        }
    }

    assert!(
        total_recorded_witnesses > 0,
        "fixture must populate and reuse fill witnesses"
    );
}
