use crate::Graph;
use crate::tests::td_fixture::{make_td, make_td_for, make_test_td};
use rustc_hash::FxHashSet;

use super::*;

#[test]
fn rooted_forest_walks_each_component_in_breadth_first_order() {
    let adj = vec![vec![1, 2], vec![0], vec![0], vec![4], vec![3]];
    let rooted = rooted_forest_from_adjacency(&adj, [2, 0, 3, 4, 1]);

    assert_eq!(rooted.order, vec![2, 0, 1, 3, 4]);
    assert_eq!(rooted.parent, vec![Some(2), Some(0), None, None, Some(3)]);
    assert_eq!(rooted.depth, vec![1, 2, 0, 0, 1]);
    assert_eq!(rooted.component_roots, vec![2, 3]);
}

#[test]
fn a_bag_path_runs_along_the_tree_and_stops_at_a_component_boundary() {
    // A path 0-1-2-3 with 4 hanging off 1, and a second component 5-6.
    let adj = vec![
        vec![1],
        vec![0, 2, 4],
        vec![1, 3],
        vec![2],
        vec![1],
        vec![6],
        vec![5],
    ];

    assert_eq!(bag_path_bfs(&adj, 3, 4), Some(vec![3, 2, 1, 4]));
    assert_eq!(bag_path_bfs(&adj, 4, 3), Some(vec![4, 1, 2, 3]));
    assert_eq!(bag_path_bfs(&adj, 2, 2), Some(vec![2]));
    assert_eq!(bag_path_bfs(&adj, 0, 5), None);
}

#[test]
fn breaking_out_of_a_bag_walk_leaves_the_bags_beyond_it_unreached() {
    let adj = vec![vec![1], vec![0, 2], vec![1, 3], vec![2]];

    let mut visited = Vec::new();
    let parent = walk_bag_forest(&adj, [0], |bag, _, _| {
        visited.push(bag);
        if bag == 2 {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    });

    assert_eq!(visited, vec![0, 1, 2]);
    assert_eq!(parent, vec![None, Some(0), Some(1), None]);
}

fn incomparable_branch_fixture() -> (Graph, TreeDecomposition) {
    let graph = Graph::new(3, [(0, 1), (0, 2)]);
    let td = make_td_for(
        3,
        vec![vec![0], vec![0, 1], vec![0, 2]],
        vec![(0, 1), (0, 2)],
    );
    (graph, td)
}

#[test]
fn compact_subsumed_bags_keeps_incomparable_branches() {
    let (graph, td) = incomparable_branch_fixture();

    let compacted = td.subsumed_bag_compaction().apply(td);

    assert_eq!(compacted.bags.len(), 2);
    assert_eq!(compacted.total_bag_size(), 4);
    assert_eq!(compacted.adj, vec![vec![1], vec![0]]);
    compacted
        .validate(&graph)
        .expect("contracting a subsumed branch bag preserves validity");
}

#[test]
fn compact_subsumed_bags_contracts_equal_bags_once() {
    let graph = Graph::new(2, [(0, 1)]);
    let td = make_td_for(2, vec![vec![0, 1], vec![0, 1]], vec![(0, 1)]);

    let compacted = td.subsumed_bag_compaction().apply(td);

    assert_eq!(compacted.bags.len(), 1);
    assert_eq!(compacted.total_bag_size(), 2);
    compacted
        .validate(&graph)
        .expect("contracting duplicate bags preserves validity");
}

#[test]
fn a_subsumed_bag_plan_reports_and_applies_the_compacted_size() {
    let (graph, td) = incomparable_branch_fixture();

    let plan = td.subsumed_bag_compaction();
    assert_eq!(plan.total_bag_size(), 4);
    let compacted = plan.apply(td);

    assert_eq!(compacted.total_bag_size(), 4);
    compacted
        .validate(&graph)
        .expect("applying a subsumed-bag plan preserves validity");
}

fn assert_no_adjacent_subsumed_bags(td: &TreeDecomposition) {
    for (bag, neighbours) in td.adj.iter().enumerate() {
        for &neighbour in neighbours {
            if neighbour <= bag {
                continue;
            }
            assert!(
                !bag_is_subset(&td.bags[bag], &td.bags[neighbour])
                    && !bag_is_subset(&td.bags[neighbour], &td.bags[bag]),
                "adjacent bags {bag} ({:?}) and {neighbour} ({:?}) are still subsumed",
                td.bags[bag].vertices,
                td.bags[neighbour].vertices,
            );
        }
    }
}

#[test]
fn compact_subsumed_bags_folds_equal_bag_chains_into_a_superset_in_one_pass() {
    // B0={0,1} — B1={0,1} — B2={0,1,2}: one pass must fold both B0 and B1 into B2.
    let k3 = Graph::new(3, [(0, 1), (1, 2), (0, 2)]);
    let td = make_td_for(
        3,
        vec![vec![0, 1], vec![0, 1], vec![0, 1, 2]],
        vec![(0, 1), (1, 2)],
    );
    let plan = td.subsumed_bag_compaction();
    assert_eq!(plan.total_bag_size(), 3);
    let compacted = plan.apply(td);
    assert_eq!(compacted.bags.len(), 1);
    assert_eq!(compacted.total_bag_size(), 3);
    assert_no_adjacent_subsumed_bags(&compacted);
    compacted.validate(&k3).expect("valid compacted K_3");

    // Out-of-order equal-bag chain B0={0,1} — B2={0,1} — B1={0,1}.
    let k2 = Graph::new(2, [(0, 1)]);
    let chain = make_td_for(
        2,
        vec![vec![0, 1], vec![0, 1], vec![0, 1]],
        vec![(0, 2), (2, 1)],
    );
    let plan = chain.subsumed_bag_compaction();
    assert_eq!(plan.total_bag_size(), 2);
    let compacted = plan.apply(chain);
    assert_eq!(compacted.bags.len(), 1);
    assert_eq!(compacted.total_bag_size(), 2);
    assert_no_adjacent_subsumed_bags(&compacted);
    compacted.validate(&k2).expect("valid compacted K_2");

    // Longer out-of-order equal-bag chain feeding into a strict superset:
    // B0={0,1} — B3={0,1} — B1={0,1} — B4={0,1} — B2={0,1,2}.
    let long = make_td_for(
        3,
        vec![
            vec![0, 1],
            vec![0, 1],
            vec![0, 1, 2],
            vec![0, 1],
            vec![0, 1],
        ],
        vec![(0, 3), (3, 1), (1, 4), (4, 2)],
    );
    let plan = long.subsumed_bag_compaction();
    assert_eq!(plan.total_bag_size(), 3);
    let compacted = plan.apply(long);
    assert_eq!(compacted.bags.len(), 1);
    assert_eq!(compacted.total_bag_size(), 3);
    assert_no_adjacent_subsumed_bags(&compacted);
    compacted.validate(&k3).expect("valid compacted long chain");

    // Multi-level nested equal-bag chains:
    // B0={0} — B1={0} — B2={0,1} — B3={0,1} — B4={0,1,2} — B5={0,1,2}.
    let tiered = make_td_for(
        3,
        vec![
            vec![0],
            vec![0],
            vec![0, 1],
            vec![0, 1],
            vec![0, 1, 2],
            vec![0, 1, 2],
        ],
        vec![(0, 1), (1, 2), (2, 3), (3, 4), (4, 5)],
    );
    let plan = tiered.subsumed_bag_compaction();
    assert_eq!(plan.total_bag_size(), 3);
    let compacted = plan.apply(tiered);
    assert_eq!(compacted.bags.len(), 1);
    assert_eq!(compacted.total_bag_size(), 3);
    assert_no_adjacent_subsumed_bags(&compacted);
    compacted
        .validate(&k3)
        .expect("valid compacted tiered chain");
}

#[test]
fn subsumed_bag_compaction_is_idempotent_across_random_equal_and_subsumed_trees() {
    let mut rng = crate::rng::search_stream(0xC049_AC71);
    for case in 0..40 {
        let n = 6 + (case % 8) as u32;
        let mut edges = Vec::new();
        for u in 0..n {
            for v in u + 1..n {
                if rng.next_u32().is_multiple_of(4) {
                    edges.push((u, v));
                }
            }
        }
        let graph = Graph::new(n, edges);
        let base =
            crate::elimination::decompose(&graph, crate::elimination::Order::MinFill, 0, None)
                .unwrap();
        // Inflate the decomposition with cloned equal-bag chains and proper
        // subset leaves, shuffling bag indices to stress index-order ties.
        let mut bags: Vec<Vec<u32>> = base.bags().iter().map(|b| b.vertices().to_vec()).collect();
        let mut tree_edges: Vec<(usize, usize)> = base.tree_edges().collect();
        for _ in 0..25 {
            let host = (rng.next_u32() as usize) % bags.len();
            let mut copy = bags[host].clone();
            if rng.next_u32().is_multiple_of(3) && copy.len() > 1 {
                let drop_idx = (rng.next_u32() as usize) % copy.len();
                copy.remove(drop_idx);
            }
            let new_id = bags.len();
            bags.push(copy);
            if rng.next_u32().is_multiple_of(2) && !tree_edges.is_empty() {
                // Subdivide an edge incident to `host` with a copy of `host`
                // so equal bags sit in the middle of paths.
                if let Some(edge) = tree_edges
                    .iter_mut()
                    .find(|(a, b)| *a == host || *b == host)
                {
                    let other = if edge.0 == host { edge.1 } else { edge.0 };
                    // Only subdivide if the new bag preserves RIP (i.e. equals host).
                    if bags[new_id].len() == bags[host].len() {
                        *edge = (host, new_id);
                        tree_edges.push((new_id, other));
                        continue;
                    }
                }
            }
            tree_edges.push((host, new_id));
        }

        // Permute bag ids so equal-bag chains cross arbitrary index orders.
        let m = bags.len();
        let mut perm: Vec<usize> = (0..m).collect();
        for i in (1..m).rev() {
            let j = (rng.next_u32() as usize) % (i + 1);
            perm.swap(i, j);
        }
        let mut inv = vec![0usize; m];
        for (new_i, &old_i) in perm.iter().enumerate() {
            inv[old_i] = new_i;
        }
        let perm_bags: Vec<Vec<u32>> = perm.iter().map(|&old_i| bags[old_i].clone()).collect();
        let perm_edges: Vec<(usize, usize)> =
            tree_edges.iter().map(|&(a, b)| (inv[a], inv[b])).collect();
        let inflated = TreeDecomposition::new(&graph, perm_bags, perm_edges).unwrap();

        let plan = inflated.subsumed_bag_compaction();
        let predicted = plan.total_bag_size();
        let compacted = plan.apply(inflated);
        compacted
            .validate(&graph)
            .expect("compacted TD stays valid");
        assert_eq!(predicted, compacted.total_bag_size());
        assert_no_adjacent_subsumed_bags(&compacted);

        // One pass must already be at fixpoint.
        let second = compacted.subsumed_bag_compaction();
        assert_eq!(second.total_bag_size(), compacted.total_bag_size());
        let again = second.apply(compacted.clone());
        assert_eq!(again.bags.len(), compacted.bags.len());
    }
}

fn covered_vertices(td: &TreeDecomposition) -> FxHashSet<u32> {
    td.bags
        .iter()
        .flat_map(|bag| bag.vertices.iter().copied())
        .collect()
}

fn glue_and_validate(
    num_vertices: u32,
    td_a: TreeDecomposition,
    td_b: TreeDecomposition,
    sep: &[u32],
) -> TreeDecomposition {
    let glued = glue_at_separator(td_a, td_b, sep).expect("glue should succeed");
    glued
        .validate(&Graph::new(num_vertices, []))
        .expect("the glued decomposition is valid");
    let seen = covered_vertices(&glued);
    for v in 0..num_vertices {
        assert!(seen.contains(&v), "vertex {v} missing from glued TD");
    }
    glued
}

#[test]
fn glue_at_separator_preserves_rip_and_covers_all_vertices() {
    // Side A: two bags covering {0, 1, 2, 3}; S = {2, 3}.
    let td_a = make_td_for(6, vec![vec![0, 1, 2], vec![1, 2, 3]], vec![(0, 1)]);
    // Side B: two bags covering {2, 3, 4, 5}; S = {2, 3}.
    let td_b = make_td_for(6, vec![vec![2, 3, 4], vec![3, 4, 5]], vec![(0, 1)]);
    let glued = glue_and_validate(6, td_a, td_b, &[2, 3]);

    // Root bag (index 0) is the separator bag.
    assert_eq!(glued.bags[0].vertices, vec![2, 3]);
}

#[test]
fn glue_at_separator_handles_sep_not_in_any_single_bag() {
    // Side A has S spread across two bags: {0,1,2} and {1,3} — no single
    // bag contains {1, 2, 3}.  Augmentation should add vertex 2 to bag 1 (on
    // the path from its src bag 0 to the chosen anchor bag 1).
    let td_a = make_td_for(7, vec![vec![0, 1, 2], vec![1, 3]], vec![(0, 1)]);
    // Side B has a single bag with all of S.
    let td_b = make_td_for(7, vec![vec![1, 2, 3, 4, 5, 6]], Vec::new());
    let glued = glue_and_validate(7, td_a, td_b, &[1, 2, 3]);

    // Separator bag at index 0 contains exactly S.
    assert_eq!(glued.bags[0].vertices, vec![1, 2, 3]);
}

#[test]
fn glue_rejects_a_side_that_does_not_contain_the_separator() {
    let td_a = make_td_for(3, vec![vec![0, 1]], Vec::new());
    let td_b = make_td_for(3, vec![vec![0, 1, 2]], Vec::new());

    assert!(glue_at_separator(td_a, td_b, &[1, 2]).is_none());
}

/// A side whose bags fall into two components has no path of bags between
/// them, so a separator vertex living in the far one cannot be carried to the
/// anchor along one. Written into both ends regardless, its bags are
/// disconnected and the glued decomposition is not one.
#[test]
fn augmenting_a_disconnected_side_for_a_separator_keeps_the_running_intersection() {
    // Side A in two components, with one separator vertex in each: whichever
    // bag is anchored, the other separator vertex is across the gap.
    let td_a = make_td(vec![vec![0, 1], vec![2, 5]], Vec::new());
    // Side B holds the whole separator in one bag.
    let td_b = make_td(vec![vec![0, 3, 4, 5]], Vec::new());

    glue_and_validate(6, td_a, td_b, &[0, 5]);
}

/// The glue sorts the bags it wrote into and leaves the rest as they are, so a
/// side whose bags came out of an algorithm in its own order still comes back
/// in ascending order and without repeats.
#[test]
fn glue_leaves_every_bag_of_both_sides_in_ascending_order() {
    // Side A arrives in an algorithm's order and needs no augmenting: bag 1
    // already holds the whole separator, so the loop writes into neither bag.
    let td_a = TreeDecomposition::from_parts(
        6,
        vec![
            TdBag::from_algorithm_order(vec![2, 0, 1]),
            TdBag::from_algorithm_order(vec![3, 2, 1]),
        ],
        vec![vec![1], vec![0]],
    );
    let td_b = make_td_for(6, vec![vec![2, 3, 4], vec![3, 4, 5]], vec![(0, 1)]);

    let glued = glue_and_validate(6, td_a, td_b, &[2, 3]);

    for bag in &glued.bags {
        assert!(
            bag.vertices.windows(2).all(|pair| pair[0] < pair[1]),
            "bag {:?} is out of order or holds a vertex twice",
            bag.vertices
        );
    }
}

#[test]
fn project_td_keeping_global_ids_preserves_ids() {
    let td = make_test_td();
    let keep = [0, 1, 2, 3];
    let proj = project_td_keeping_global_ids(&td, &keep).unwrap();

    let seen = covered_vertices(&proj);
    for &v in &seen {
        assert!(
            keep.contains(&v),
            "projected bag contains non-kept vertex {}",
            v
        );
    }
    for v in [0, 1, 2, 3] {
        assert!(seen.contains(&v), "vertex {} missing after projection", v);
    }
}

#[test]
fn project_td_full_set() {
    let td = make_test_td();
    let all: Vec<u32> = (0..6).collect();
    let proj = td.project(&all).unwrap();
    assert_eq!(proj.decomposition().bags.len(), 3);
    assert_eq!(proj.local_to_original(), [0, 1, 2, 3, 4, 5]);
}

#[test]
fn project_td_subset_removes_empty_bags() {
    let td = make_test_td();
    // Keep only vertices {0, 1, 2} — bag2 ({3,4,5}) becomes empty.
    let keep = [0, 1, 2];
    let proj = td.project(&keep).unwrap();
    // bag0 and bag1 survive (bag1 has {1,2} after projection).
    assert_eq!(proj.decomposition().bags.len(), 2);
    assert_eq!(proj.local_to_original(), [0, 1, 2]);
}

#[test]
fn project_td_contracts_through_empty() {
    // Keep {0, 1, 4, 5} — bag1 becomes empty, bag0 and bag2 should be connected.
    let td = make_td(
        vec![vec![0, 1], vec![2, 3], vec![4, 5]],
        vec![(0, 1), (1, 2)],
    );
    let keep = [0, 1, 4, 5];
    let proj = td.project(&keep).unwrap();
    assert_eq!(proj.decomposition().bags.len(), 2);
    assert!(proj.decomposition().adj[0].contains(&1));
    assert!(proj.decomposition().adj[1].contains(&0));
}

#[test]
fn project_td_single_vertex() {
    let td = make_test_td();
    let keep = [3];
    let proj = td.project(&keep).unwrap();
    // Vertex 3 is in bag1 and bag2, so both survive (each with just {0} after
    // renumbering).
    assert!(!proj.decomposition().bags.is_empty());
    assert_eq!(proj.local_to_original(), [3]);
}

#[test]
fn empty_projection_is_an_empty_decomposition() {
    let td = make_test_td();
    let keep = [];

    assert!(project_td_keeping_global_ids(&td, &keep).is_none());
    let projection = td.project(&keep).unwrap();
    assert!(projection.decomposition().bags().is_empty());
    assert!(projection.local_to_original().is_empty());
}

#[test]
fn gluing_requires_a_bag_on_each_side() {
    let empty = make_td_for(1, Vec::new(), Vec::new());
    let one = make_td_for(1, vec![vec![0]], Vec::new());

    assert!(glue_at_separator(empty.clone(), one.clone(), &[]).is_none());
    assert!(glue_at_separator(one, empty, &[]).is_none());
}

#[test]
fn a_disjoint_union_keeps_every_bag_and_joins_the_two_with_nothing() {
    let left = make_td_for(6, vec![vec![0, 1], vec![1, 2]], vec![(0, 1)]);
    let right = make_td_for(6, vec![vec![3, 4], vec![4, 5]], vec![(0, 1)]);

    let united = disjoint_union(left.clone(), right.clone()).expect("the two cover one graph");

    assert_eq!(united.bags, [left.bags, right.bags].concat());
    assert_eq!(united.adj, vec![vec![1], vec![0], vec![3], vec![2]]);
    united
        .validate(&Graph::new(6, [(0, 1), (1, 2), (3, 4), (4, 5)]))
        .expect("a forest is a decomposition of a graph in two components");
}

#[test]
fn a_disjoint_union_rejects_two_different_vertex_counts() {
    let left = make_td_for(2, vec![vec![0, 1]], Vec::new());
    let right = make_td_for(3, vec![vec![2]], Vec::new());

    assert!(disjoint_union(left, right).is_none());
}

/// The subset test against a large bag, for small bags anywhere in its range
/// and of every size up to its own, agrees with a direct lookup.
#[test]
fn a_bag_is_a_subset_of_a_large_bag_exactly_when_each_vertex_is_in_it() {
    let large: Vec<u32> = (0..5_000).filter(|v| v % 3 != 1).collect();
    let right = TdBag::already_sorted(large.clone());
    let mut lefts: Vec<Vec<u32>> = vec![
        vec![],
        vec![0],
        vec![1],
        vec![4_998],
        vec![4_999],
        vec![0, 4_998],
        vec![2, 3, 2_000, 2_001, 4_997],
        vec![2, 3, 2_000, 2_002, 4_997],
        vec![3, 3, 3, 6],
        large.clone(),
        large[1..large.len() - 1].to_vec(),
    ];
    for step in [1, 2, 7, 64, 999] {
        lefts.push(large.iter().copied().step_by(step).collect());
        lefts.push((0..5_000).step_by(step).collect());
    }
    for left in lefts {
        let direct = left
            .iter()
            .all(|vertex| large.binary_search(vertex).is_ok());
        let bag = TdBag::already_sorted(left.clone());
        assert_eq!(
            bag_is_subset(&bag, &right),
            direct,
            "{:?}",
            &left[..left.len().min(8)]
        );
    }
}

/// A star of small bags around a large one, as an elimination stopped at its
/// budget leaves: the bags inside the centre are contracted into it, and the
/// others stay.
#[test]
fn small_bags_inside_a_large_one_are_contracted_into_it() {
    let centre: Vec<u32> = (0..2_000).collect();
    let mut bags = vec![centre];
    let mut edges = Vec::new();
    for leaf in 0..1_000u32 {
        // Even leaves lie inside the centre, odd ones reach a vertex of their
        // own.
        let own = if leaf % 2 == 0 {
            2 * leaf + 1
        } else {
            2_000 + leaf
        };
        bags.push(vec![2 * leaf, own]);
        edges.push((0, bags.len() - 1));
    }
    let td = make_td(bags, edges);
    let plan = td.subsumed_bag_compaction();
    assert_eq!(plan.total_bag_size(), 2_000 + 500 * 2);
}

#[test]
fn project_bags_where_handles_deep_empty_chain_and_matches_ancestor_walk() {
    // A broom of 1 kept root, 10,000 empty chain bags, and 10,000 kept leaves:
    // walking ancestors per leaf would take 10^8 steps; top-down reattachment
    // takes O(bags) and connects every leaf directly to bag 0 in order.
    let chain = 10_000usize;
    let leaves = 10_000usize;
    let total = 1 + chain + leaves;
    let mut bags = Vec::with_capacity(total);
    let mut edges = Vec::with_capacity(total - 1);
    bags.push(vec![0u32, 1]);
    for i in 1..=chain {
        bags.push(vec![1u32]);
        edges.push((i - 1, i));
    }
    for j in 0..leaves {
        let id = 1 + chain + j;
        bags.push(vec![0u32, 1]);
        edges.push((chain, id));
    }
    let td = make_td_for(2, bags, edges);
    let projected = project_bags_where(&td, |v| v == 0).expect("root and leaves survive");
    assert_eq!(projected.bags.len(), 1 + leaves);
    assert_eq!(projected.adj[0], (1..=leaves).collect::<Vec<_>>());
    for neighbours in &projected.adj[1..] {
        assert_eq!(neighbours, &[0]);
    }

    // Differential check against the direct ancestor walk on a multi-component
    // forest with empty roots, branching empty regions, and out-of-order ids.
    let forest_bags = vec![
        vec![9u32], // 0: empty component root
        vec![0, 9], // 1: kept
        vec![9],    // 2: dropped
        vec![9],    // 3: dropped
        vec![1, 9], // 4: kept
        vec![2, 9], // 5: kept
        vec![9],    // 6: empty second-component root
        vec![3, 9], // 7: kept
        vec![9],    // 8: dropped
        vec![4, 9], // 9: kept
        vec![5, 9], // 10: kept
    ];
    let forest_edges = vec![
        (0, 2),
        (2, 1),
        (2, 3),
        (3, 4),
        (1, 5),
        (6, 7),
        (7, 8),
        (8, 9),
        (6, 10),
    ];
    let forest = make_td_for(10, forest_bags, forest_edges);
    let actual = project_bags_where(&forest, |v| v != 9).expect("kept bags exist");

    let n = forest.bags.len();
    let non_empty: Vec<usize> = (0..n)
        .filter(|&i| forest.bags[i].vertices.iter().any(|&v| v != 9))
        .collect();
    let mut old_to_new = vec![None; n];
    for (new_i, &old_i) in non_empty.iter().enumerate() {
        old_to_new[old_i] = Some(new_i);
    }
    let parent = walk_bag_forest(&forest.adj, 0..n, |_, _, _| ControlFlow::Continue(()));
    let mut expected_adj = vec![Vec::new(); non_empty.len()];
    for &old_i in &non_empty {
        let new_i = old_to_new[old_i].unwrap();
        let mut anc = parent[old_i];
        while let Some(old_anc) = anc {
            if let Some(new_j) = old_to_new[old_anc] {
                expected_adj[new_i].push(new_j);
                expected_adj[new_j].push(new_i);
                break;
            }
            anc = parent[old_anc];
        }
    }
    assert_eq!(actual.adj, expected_adj);
}
