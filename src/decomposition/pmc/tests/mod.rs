use std::time::{Duration, Instant};

use rustc_hash::FxHashSet;

use super::sets::Adjacency;
use super::{BagPool, Limits, recombine};
use crate::{Graph, TreeDecomposition};

fn pool_of(decompositions: &[&TreeDecomposition]) -> BagPool {
    let mut pool = BagPool::new(Limits::standard());
    for decomposition in decompositions {
        pool.absorb(decomposition, 0);
    }
    pool
}

/// A path of `n` vertices.
fn path(n: u32) -> Graph {
    Graph::new(n, (0..n.saturating_sub(1)).map(|v| (v, v + 1)))
}

fn path_with_td(n: u32) -> (Graph, TreeDecomposition) {
    let graph = path(n);
    let td = TreeDecomposition::new(
        &graph,
        (0..n.saturating_sub(1))
            .map(|v| vec![v, v + 1])
            .collect::<Vec<_>>(),
        (0..n.saturating_sub(2) as usize).map(|edge| (edge, edge + 1)),
    )
    .unwrap();
    (graph, td)
}

/// The `n × n` grid, vertex `n * row + column`.
fn square_grid(n: u32) -> Graph {
    let mut edges = Vec::new();
    for row in 0..n {
        for column in 0..n {
            let vertex = row * n + column;
            if column + 1 < n {
                edges.push((vertex, vertex + 1));
            }
            if row + 1 < n {
                edges.push((vertex, vertex + n));
            }
        }
    }
    Graph::new(n * n, edges)
}

/// The 3 × 3 grid, vertex `3 * row + column`. Its treewidth is 3.
fn grid() -> Graph {
    square_grid(3)
}

/// Two four-cycles with a chord each, joined at cut vertex 3.
fn two_chorded_four_cycles() -> Graph {
    Graph::new(
        7,
        [
            (0, 1),
            (1, 2),
            (2, 3),
            (3, 0),
            (0, 2),
            (3, 4),
            (4, 5),
            (5, 6),
            (6, 3),
            (3, 5),
        ],
    )
}

fn four_cycle() -> Graph {
    Graph::new(4, [(0, 1), (1, 2), (2, 3), (3, 0)])
}

fn recombine_and_validate(pool: &BagPool, graph: &Graph) -> TreeDecomposition {
    let built = recombine(pool, graph, None).expect("the pool holds a decomposition");
    built.validate(graph).expect("valid");
    built
}

fn search_and_validate(graph: &Graph, bags: &[Vec<u32>]) -> TreeDecomposition {
    let adjacency = Adjacency::of(graph).expect("the rows fit");
    let sets: Vec<_> = bags.iter().map(|bag| adjacency.set_of(bag)).collect();
    let built = super::search(&sets, graph, &adjacency, Limits::standard(), None)
        .expect("the bags hold a whole decomposition");
    built.validate(graph).expect("valid");
    built
}

#[test]
fn an_empty_pool_gives_nothing() {
    let graph = path(4);
    let pool = BagPool::new(Limits::standard());
    assert!(recombine(&pool, &graph, None).is_none());
}

#[test]
fn the_pool_keeps_the_best_few_decompositions() {
    let (graph, narrow) = path_with_td(4);
    let wide = TreeDecomposition::new(&graph, [vec![0, 1, 2, 3]], []).unwrap();
    let mut pool = BagPool::new(Limits::standard());
    for slot in 0..8 {
        pool.absorb(&wide, slot);
        pool.absorb(&narrow, slot);
    }
    // One decomposition per slot, and each slot kept the narrower of the two
    // offered to it.
    assert_eq!(pool.len(), 8);
    let built = recombine_and_validate(&pool, &graph);
    assert_eq!(built.treewidth(), 1);
}

/// Every stage that produced a decomposition is in the pool, and when they do
/// not all fit, each still gives up bags rather than being dropped.
#[test]
fn a_full_pool_shares_its_bags_out() {
    let (graph, along) = path_with_td(9);
    let mut pool = BagPool::new(Limits {
        bags: 4,
        ..Limits::standard()
    });
    for slot in 0..4 {
        pool.absorb(&along, slot);
    }
    assert_eq!(pool.len(), 4);
    recombine_and_validate(&pool, &graph);
}

#[test]
fn a_pool_from_one_decomposition_rebuilds_it() {
    let (graph, td) = path_with_td(6);
    let pool = pool_of(&[&td]);
    let built = recombine_and_validate(&pool, &graph);
    assert_eq!(built.treewidth(), 1);
}

#[test]
fn the_search_never_comes_back_wider_than_the_pool_it_read() {
    // A four-cycle with a chord: treewidth 2, and a decomposition of width 3
    // in the pool as well.
    let graph = Graph::new(5, [(0, 1), (1, 2), (2, 3), (3, 0), (0, 2), (2, 4)]);
    let wide = TreeDecomposition::new(&graph, [vec![0, 1, 2, 3], vec![2, 4]], [(0, 1)]).unwrap();
    let narrow = TreeDecomposition::new(
        &graph,
        [vec![0, 1, 2], vec![0, 2, 3], vec![2, 4]],
        [(0, 1), (0, 2)],
    )
    .unwrap();
    let pool = pool_of(&[&wide, &narrow]);
    let built = recombine_and_validate(&pool, &graph);
    assert!(built.treewidth() <= narrow.treewidth());
}

/// Two decompositions of the same graph, each narrow on one half and wide on
/// the other. Neither is narrower than the other overall, and the bags that
/// make a narrow decomposition of the whole graph are split between them.
#[test]
fn it_glues_a_narrower_tree_out_of_two_candidates() {
    // Two four-cycles with a chord each, joined at a cut vertex. Each cycle is
    // decomposed by its two triangles, or badly by one bag of four.
    //   left:  0-1-2-3-0 with the chord 0-2
    //   right: 3-4-5-6-3 with the chord 3-5
    let graph = two_chorded_four_cycles();
    // Narrow on the left, wide on the right.
    let left = TreeDecomposition::new(
        &graph,
        [vec![0, 1, 2], vec![0, 2, 3], vec![3, 4, 5, 6]],
        [(0, 1), (1, 2)],
    )
    .unwrap();
    // Wide on the left, narrow on the right.
    let right = TreeDecomposition::new(
        &graph,
        [vec![0, 1, 2, 3], vec![3, 4, 5], vec![3, 5, 6]],
        [(0, 1), (1, 2)],
    )
    .unwrap();
    assert_eq!(left.treewidth(), 3);
    assert_eq!(right.treewidth(), 3);
    // The bags of the two, read by the programme as they are: the pool would
    // minimalise them first, and this is about what the search does with a
    // list, not about what minimalisation does to one decomposition.
    let mut bags: Vec<Vec<u32>> = Vec::new();
    for decomposition in [&left, &right] {
        for bag in decomposition.bags() {
            let mut vertices = bag.vertices().to_vec();
            vertices.sort_unstable();
            if !bags.contains(&vertices) {
                bags.push(vertices);
            }
        }
    }
    let built = search_and_validate(&graph, &bags);
    // Neither candidate is narrower than 3; the four triangles between them
    // are a decomposition of width 2, and no candidate had them together.
    assert_eq!(built.treewidth(), 2);
}

#[test]
fn a_passed_deadline_gives_nothing() {
    let (graph, td) = path_with_td(6);
    let pool = pool_of(&[&td]);
    let past = Instant::now() - Duration::from_secs(1);
    assert!(recombine(&pool, &graph, Some(past)).is_none());
}

#[test]
fn a_disconnected_graph_comes_back_whole() {
    let graph = Graph::new(5, [(0, 1), (1, 2), (3, 4)]);
    let td = TreeDecomposition::new(
        &graph,
        [vec![0, 1], vec![1, 2], vec![3, 4]],
        [(0, 1), (1, 2)],
    )
    .unwrap();
    let pool = pool_of(&[&td]);
    let built = recombine_and_validate(&pool, &graph);
    assert_eq!(built.treewidth(), 1);
}

/// The search stops taking bags in when it reaches its cap. What it has by
/// then is still a decomposition of the whole graph, or nothing.
#[test]
fn a_full_block_map_gives_a_valid_answer_or_none() {
    let (graph, td) = path_with_td(8);
    for block_vertices in 0..64 {
        let mut pool = BagPool::new(Limits {
            block_vertices,
            ..Limits::standard()
        });
        pool.absorb(&td, 0);
        if let Some(built) = recombine(&pool, &graph, None) {
            built.validate(&graph).expect("valid");
        }
    }
}

/// The growth pass re-decomposes the pieces around the widest bags of an
/// answer and adds what it finds, so the second run has bags the pool never
/// held.
#[test]
fn growth_adds_bags_the_pool_did_not_hold() {
    // Two chorded four-cycles joined at a vertex again, but the pool is given
    // only the coarse decomposition: one bag per cycle.
    let graph = two_chorded_four_cycles();
    let coarse =
        TreeDecomposition::new(&graph, [vec![0, 1, 2, 3], vec![3, 4, 5, 6]], [(0, 1)]).unwrap();
    let bags: Vec<Vec<u32>> = coarse
        .bags()
        .iter()
        .map(|bag| bag.vertices().to_vec())
        .collect();
    let held = bags.len();
    let adjacency = Adjacency::of(&graph).expect("the rows fit");
    let mut sets: Vec<_> = bags.iter().map(|bag| adjacency.set_of(bag)).collect();
    assert!(super::grow(
        &mut sets,
        &coarse,
        &adjacency,
        Limits::standard(),
        None
    ));
    assert!(sets.len() > held);
    let built = super::search(&sets, &graph, &adjacency, Limits::standard(), None)
        .expect("the longer list holds a decomposition");
    built.validate(&graph).expect("valid");
    assert!(built.treewidth() <= coarse.treewidth());
}

/// The Bouchitté–Todinca test, on sets whose status can be read off the graph.
#[test]
fn the_potential_maximal_clique_test_agrees_with_small_graphs() {
    // A four-cycle: its minimal separators are {0,2} and {1,3}, and its
    // potential maximal cliques are the four triangles, since every minimal
    // triangulation adds one chord.
    let graph = four_cycle();
    let adjacency = Adjacency::of(&graph).expect("the rows fit");
    let mut scratch = super::sets::Scratch::new(&adjacency);
    for triple in [vec![0, 1, 2], vec![1, 2, 3], vec![0, 2, 3], vec![0, 1, 3]] {
        assert!(super::merge::is_potential_maximal_clique(
            &triple,
            &adjacency,
            &mut scratch
        ));
    }
    // A single edge is a minimal separator, so the two components either side
    // of {0,2} both have it whole on their border and it is not one.
    assert!(!super::merge::is_potential_maximal_clique(
        &[0, 2],
        &adjacency,
        &mut scratch
    ));
    // The whole graph is: nothing is left outside it, and both non-adjacent
    // pairs would have to be covered by a component that does not exist — but
    // there is no component at all, so the pairs are uncovered.
    assert!(!super::merge::is_potential_maximal_clique(
        &[0, 1, 2, 3],
        &adjacency,
        &mut scratch
    ));
}

/// The cliques the caller already holds are dropped before the
/// potential-maximal-clique test, which is where the pass over the graph is,
/// and the rest of the answer is what it was.
#[test]
fn a_pooled_triangulation_leaves_out_the_cliques_the_caller_holds() {
    // The four-cycle, whose potential maximal cliques are its four triangles.
    let graph = four_cycle();
    let adjacency = Adjacency::of(&graph).expect("the rows fit");
    let mut scratch = super::sets::Scratch::new(&adjacency);
    let mut state = super::merge::Loop::new(&graph, &adjacency, Limits::standard(), 0);
    let focus: Vec<u32> = (0..4).collect();

    // One draw, so the triangulation is the deterministic one and the three
    // calls below differ only in what they are told the caller holds.
    let nothing = FxHashSet::default();
    let cliques = state.triangulate_pooled(&focus, 3, 1, &nothing, &mut scratch, None);
    assert!(
        !cliques.is_empty(),
        "a minimal triangulation of the four-cycle has a potential maximal clique"
    );

    let first: FxHashSet<_> = std::iter::once(cliques[0].clone()).collect();
    let rest = state.triangulate_pooled(&focus, 3, 1, &first, &mut scratch, None);
    let mut expected = cliques.clone();
    expected.retain(|clique| *clique != cliques[0]);
    assert_eq!(rest, expected);

    let all: FxHashSet<_> = cliques.iter().cloned().collect();
    let none = state.triangulate_pooled(&focus, 3, 1, &all, &mut scratch, None);
    assert!(none.is_empty(), "every clique was already held");
}

#[test]
fn the_merge_loop_never_comes_back_wider_than_it_started() {
    let graph = grid();
    let wide = TreeDecomposition::new(
        &graph,
        [vec![0, 1, 2, 3, 4, 5], vec![3, 4, 5, 6, 7, 8]],
        [(0, 1)],
    )
    .unwrap();
    let found = super::merge_loop(
        &graph,
        Some(&wide),
        0,
        Limits::standard(),
        Some(Instant::now() + Duration::from_millis(500)),
    )
    .expect("the loop settles on a small graph");
    found.validate(&graph).expect("a valid decomposition");
    assert!(found.treewidth() <= wide.treewidth());
}

#[test]
fn the_merge_loop_stops_at_a_passed_deadline() {
    let graph = grid();
    let start = TreeDecomposition::new(&graph, [(0..9).collect::<Vec<u32>>()], []).unwrap();
    assert!(
        super::merge_loop(
            &graph,
            Some(&start),
            0,
            Limits::standard(),
            Some(Instant::now() - Duration::from_millis(1)),
        )
        .is_none()
    );
}

#[test]
fn the_merge_loop_decomposes_a_graph_on_its_own() {
    let graph = grid();
    let found = super::decompose_by_merging(&graph, 0, Some(Duration::from_millis(500)))
        .expect("the construction answers");
    found.validate(&graph).expect("a valid decomposition");
    // The 3 x 3 grid has treewidth 3, and a minimal triangulation of it does
    // not do worse.
    assert_eq!(found.treewidth(), 3);
}

#[test]
fn a_disconnected_graph_merges() {
    let graph = Graph::new(6, [(0, 1), (1, 2), (3, 4), (4, 5)]);
    let found = super::decompose_by_merging(&graph, 0, Some(Duration::from_millis(500)))
        .expect("the construction answers");
    found.validate(&graph).expect("a valid decomposition");
    assert_eq!(found.treewidth(), 1);
}

/// Three graphs and, for each, a fixed list of bags: what the programme reads
/// off a list is a property of the list and the graph, so these numbers hold
/// whatever the sets are held in.
fn fixed_lists() -> Vec<(Graph, Vec<Vec<u32>>)> {
    let mut cases = Vec::new();
    for graph in [square_grid(4), square_grid(5), scattered(30)] {
        let mut bags: Vec<Vec<u32>> = Vec::new();
        for order in [
            crate::elimination::Order::MinFill,
            crate::elimination::Order::MinDegree,
            crate::elimination::Order::MinimalTriangulation,
        ] {
            let decomposition =
                crate::elimination::decompose(&graph, order, 0, None).expect("an order");
            for bag in decomposition.bags() {
                let mut vertices = bag.vertices().to_vec();
                vertices.sort_unstable();
                if !bags.contains(&vertices) {
                    bags.push(vertices);
                }
            }
        }
        cases.push((graph, bags));
    }
    cases
}

/// A graph with no structure to it, built from a fixed rule so the list the
/// test reads is the same on every machine.
fn scattered(n: u32) -> Graph {
    let mut edges = Vec::new();
    for left in 0..n {
        for right in left + 1..n {
            if (left * 7 + right * 13 + left * right) % 11 < 3 {
                edges.push((left, right));
            }
        }
    }
    Graph::new(n, edges)
}

#[test]
fn the_programme_reads_the_widths_it_always_read() {
    let expected = [(4u32, 48usize), (5, 87), (13, 150)];
    for ((graph, bags), (width, total)) in fixed_lists().into_iter().zip(expected) {
        let built = search_and_validate(&graph, &bags);
        assert_eq!(built.quality_key(), (width, total));
    }
}

/// The pooled programme reads only the bags it was given. The local step
/// triangulates the piece two of those bags leave between them, so it can hand
/// the programme bags no pooled tree holds — and on this graph that is a
/// narrower tree than the pool admits on its own.
#[test]
fn the_local_step_beats_the_pooled_bags() {
    let graph = scattered(30);
    let mut pool = BagPool::new(Limits::standard());
    for (slot, order) in [
        crate::elimination::Order::MinFill,
        crate::elimination::Order::MinDegree,
    ]
    .into_iter()
    .enumerate()
    {
        let decomposition =
            crate::elimination::decompose(&graph, order, 0, None).expect("an order");
        pool.absorb(&decomposition, slot as u32);
    }
    let pooled = recombine_and_validate(&pool, &graph);
    assert_eq!(pooled.treewidth(), 13);
    let built = super::local_merge(&pool, &graph, &pooled, 0, None)
        .expect("the local step found something narrower");
    built.validate(&graph).expect("valid");
    assert_eq!(built.treewidth(), 12);
}

/// Nothing to improve on: the step hands back nothing rather than the answer it
/// was given.
#[test]
fn the_local_step_declines_a_decomposition_it_cannot_beat() {
    let (graph, td) = path_with_td(6);
    let pool = pool_of(&[&td]);
    assert!(super::local_merge(&pool, &graph, &td, 0, None).is_none());
}

#[test]
fn a_cap_cannot_repeat_vertices_outside_its_block() {
    let graph = Graph::new(6, [(0, 3), (1, 3), (0, 2), (2, 4), (4, 5)]);
    // With [0, 3] at the root, the block {2, 4, 5} has separator {0}.
    // The bag [0, 1, 2] cannot cap it: vertex 1 lies outside that block.
    let bags = [vec![0, 3], vec![0, 1, 2], vec![2, 4], vec![4, 5]];
    let built = search_and_validate(&graph, &bags);
    assert_eq!(built.treewidth(), 2);
}

#[test]
fn merge_fallback_uses_only_the_remaining_budget() {
    let graph = square_grid(40);
    let mut exercised = false;
    for micros in [1, 10, 100, 1_000, 10_000] {
        let budget = Duration::from_micros(micros);
        let clock = crate::meter::arm(Instant::now());
        let mark = crate::meter::units_spent();
        let deadline = crate::meter::now() + budget;
        let found = super::merge_loop(&graph, None, 0, Limits::standard(), Some(deadline));
        let spent = crate::meter::units_spent() - mark;
        let expired = crate::meter::now() >= deadline;
        drop(clock);
        if found.is_some() || !expired {
            continue;
        }
        let clock = crate::meter::arm(Instant::now());
        let mark = crate::meter::units_spent();
        let fallback = crate::elimination::decompose(
            &graph,
            crate::elimination::Order::MinFill,
            0,
            Some(Duration::ZERO),
        )
        .unwrap();
        fallback.validate(&graph).unwrap();
        let completion_work = crate::meter::units_spent() - mark;
        drop(clock);
        let _clock = crate::meter::arm(Instant::now());
        let mark = crate::meter::units_spent();
        let tree = super::decompose_by_merging(&graph, 0, Some(budget)).unwrap();
        tree.validate(&graph).unwrap();
        let actual = crate::meter::units_spent() - mark;
        assert!(
            actual <= spent + completion_work,
            "budget {micros}: merge {spent}, completion {completion_work}, actual {actual}"
        );
        exercised = true;
    }
    assert!(exercised, "fixture must reach the fallback");
}

#[test]
fn local_merge_exits_early_when_bag_list_is_already_full() {
    let graph = scattered(30);
    let min_fill =
        crate::elimination::decompose(&graph, crate::elimination::Order::MinFill, 0, None)
            .expect("an order");
    let min_deg =
        crate::elimination::decompose(&graph, crate::elimination::Order::MinDegree, 0, None)
            .expect("an order");

    // Cap the list at the starting decomposition's bag count so `list.full()`
    // holds immediately upon setup.
    let tight = Limits {
        bags: min_fill.bags().len(),
        ..Limits::standard()
    };
    let mut pool = BagPool::new(tight);
    pool.absorb(&min_fill, 0);
    pool.absorb(&min_deg, 1);
    assert!(super::local_merge(&pool, &graph, &min_fill, 0, None).is_none());

    // Cap by stored vertex count as well.
    let tight_vertices = Limits {
        pool_vertices: min_fill.total_bag_size(),
        ..Limits::standard()
    };
    let mut pool_v = BagPool::new(tight_vertices);
    pool_v.absorb(&min_fill, 0);
    pool_v.absorb(&min_deg, 1);
    assert!(super::local_merge(&pool_v, &graph, &min_fill, 0, None).is_none());
}

#[test]
fn is_subset_of_union_and_split_borders_match_full_set_operations() {
    let graph = Graph::new(
        10,
        [
            (0, 1),
            (1, 2),
            (2, 3),
            (3, 0),
            (2, 4),
            (4, 5),
            (6, 7),
            (7, 8),
        ],
    );
    let adjacency = Adjacency::of(&graph).unwrap();
    let mut scratch = super::sets::Scratch::new(&adjacency);

    let a = adjacency.set_of(&[0, 2, 5]);
    let b = adjacency.set_of(&[1, 3, 5]);
    let mut union = a.clone();
    union.union_with(&b);
    for subset in [
        &[][..],
        &[0, 1, 5][..],
        &[0, 1, 2, 3, 5][..],
        &[0, 4][..],
        &[9][..],
    ] {
        let candidate = adjacency.set_of(subset);
        assert_eq!(
            candidate.is_subset_of_union(&a, &b),
            candidate.is_subset(&union)
        );
    }

    for removed_vertices in [&[2u32][..], &[1, 3][..], &[2, 7][..], &[0, 1, 2, 3][..]] {
        let removed = adjacency.set_of(removed_vertices);
        let expected: Vec<_> = adjacency
            .split(&removed, &mut scratch)
            .borders
            .into_iter()
            .filter(|border| !border.is_empty())
            .collect();
        let actual = adjacency.split_borders(&removed, &mut scratch);
        assert_eq!(actual, expected);
    }
}
