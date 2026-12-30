use goatd::{
    Graph,
    elimination::{self, Order, Prepared, RunConfig, RunOutcome},
};

/// The cube: every vertex has degree three and fill three, no reduction
/// applies, and the first step is a tie among all eight vertices.
fn cube() -> Graph {
    let edges = (0..8u32).flat_map(|v| {
        [1, 2, 4]
            .into_iter()
            .map(move |bit| (v, v ^ bit))
            .filter(|&(u, w)| u < w)
    });
    Graph::new(8, edges)
}

#[test]
fn ranked_min_fill_breaks_the_first_tie_by_rank_for_every_seed() {
    let graph = cube();
    for first in [0u32, 5, 7] {
        let ranks: Vec<u32> = (0..8).map(|v| if v == first { 0 } else { 1 + v }).collect();
        let reference =
            elimination::decompose(&graph, Order::MinFillRanked { ranks: &ranks }, 0, None)
                .unwrap();
        reference.validate(&graph).unwrap();
        // The first step's bag is the first vertex and its three neighbours.
        let mut bag = reference.bags()[0].vertices().to_vec();
        bag.sort_unstable();
        let mut expected = vec![first, first ^ 1, first ^ 2, first ^ 4];
        expected.sort_unstable();
        assert_eq!(bag, expected);
        for seed in [1, 9] {
            let again =
                elimination::decompose(&graph, Order::MinFillRanked { ranks: &ranks }, seed, None)
                    .unwrap();
            assert_eq!(again.bags(), reference.bags());
        }
    }
}

#[test]
fn ranked_min_fill_rejects_a_rank_count_that_does_not_match_the_graph() {
    let graph = cube();
    let ranks = vec![0u32; 7];
    assert!(
        elimination::decompose(&graph, Order::MinFillRanked { ranks: &ranks }, 0, None).is_err()
    );
}

fn bag_sets(tree: &goatd::TreeDecomposition) -> Vec<Vec<u32>> {
    tree.bags()
        .iter()
        .map(|bag| {
            let mut vertices = bag.vertices().to_vec();
            vertices.sort_unstable();
            vertices
        })
        .collect()
}

#[test]
fn an_unreduced_ranked_order_eliminates_every_vertex_in_rank_order() {
    // The path 0-1-2-3-4, eliminated 2, 0, 4, 1, 3. The reductions would
    // take the twigs 0 and 4 first.
    let graph = Graph::new(5, [(0, 1), (1, 2), (2, 3), (3, 4)]);
    let ranks = [1, 3, 0, 4, 2];
    let mut prepared = Prepared::unreduced(&graph);
    let RunOutcome::Completed(tree) = prepared
        .run(Order::Ranked { ranks: &ranks }, 0, RunConfig::default())
        .unwrap()
    else {
        panic!("an unbounded run completes");
    };
    tree.validate(&graph).unwrap();
    assert_eq!(
        bag_sets(&tree),
        vec![vec![1, 2, 3], vec![0, 1], vec![3, 4], vec![1, 3], vec![3]]
    );
    // Eliminating 2 first makes a bag of width 2.
    let bounded = prepared
        .run(
            Order::Ranked { ranks: &ranks },
            0,
            RunConfig::default().with_width_bound(Some(1)),
        )
        .unwrap();
    assert_eq!(bounded, RunOutcome::WidthAborted);
}

#[test]
fn an_unreduced_ranked_min_fill_still_breaks_ties_by_rank() {
    let graph = cube();
    let ranks: Vec<u32> = (0..8).rev().collect();
    let mut prepared = Prepared::unreduced(&graph);
    let RunOutcome::Completed(tree) = prepared
        .run(
            Order::MinFillRanked { ranks: &ranks },
            3,
            RunConfig::default(),
        )
        .unwrap()
    else {
        panic!("an unbounded run completes");
    };
    tree.validate(&graph).unwrap();
    assert_eq!(bag_sets(&tree)[0], vec![3, 5, 6, 7]);
}

#[test]
fn multi_component_ranked_order_breaks_ties_by_global_vertex_id() {
    // Component 0 is a star with hub 100 and leaves 0, 2..=99; component 1 is
    // the edge (1, 101). Under uniform ranks every vertex ties, so global
    // vertex-id order eliminates the leaves before hub 100 (width 1). BFS
    // visit order from 0 would visit hub 100 second (width 98).
    let mut edges = vec![(0, 100), (1, 101)];
    for leaf in 2..100 {
        edges.push((leaf, 100));
    }
    let graph = Graph::new(102, edges);
    let ranks = vec![0u32; 102];
    let RunOutcome::Completed(tree) = Prepared::unreduced(&graph)
        .run(Order::Ranked { ranks: &ranks }, 0, RunConfig::default())
        .unwrap()
    else {
        panic!("an unbounded run completes");
    };
    tree.validate(&graph).unwrap();
    assert_eq!(tree.treewidth(), 1);

    let elimination::TraceOutcome::Completed(traced) = elimination::trace(
        &graph,
        Order::Ranked { ranks: &ranks },
        0,
        RunConfig::default(),
    )
    .unwrap() else {
        panic!("an unbounded trace completes");
    };
    let traced_td = traced.decomposition(&graph).unwrap();
    assert_eq!(tree.treewidth(), traced_td.treewidth());
    let mut got = bag_sets(&tree);
    let mut expected = bag_sets(&traced_td);
    got.sort();
    expected.sort();
    assert_eq!(got, expected);
}

#[test]
fn multi_component_ranked_and_weighted_min_fill_break_ties_by_global_id() {
    // Component 0: a 4-cycle on vertices {0, 10, 2, 3} with edges (0,10),
    // (10,2), (2,3), (3,0), where all four vertices tie on fill (1), degree
    // (2), and rank (0). BFS from 0 visits 10 before 2, giving 10 a lower
    // local index unless the component is sorted. Component 1: edge (1, 11).
    let edges = vec![(0, 10), (10, 2), (2, 3), (3, 0), (1, 11)];
    let graph = Graph::new(12, edges);
    let ranks = vec![0u32; 12];
    let weights = vec![1u64; 12];

    for order in [
        Order::MinFillRanked { ranks: &ranks },
        Order::MinFillWeighted {
            ranks: &ranks,
            weights: &weights,
        },
    ] {
        let RunOutcome::Completed(tree) = Prepared::unreduced(&graph)
            .run(order, 0, RunConfig::default())
            .unwrap()
        else {
            panic!("an unbounded run completes");
        };
        let elimination::TraceOutcome::Completed(traced) =
            elimination::trace(&graph, order, 0, RunConfig::default()).unwrap()
        else {
            panic!("an unbounded trace completes");
        };
        let traced_td = traced.decomposition(&graph).unwrap();
        let mut got = bag_sets(&tree);
        let mut expected = bag_sets(&traced_td);
        got.sort();
        expected.sort();
        assert_eq!(got, expected);
    }
}
