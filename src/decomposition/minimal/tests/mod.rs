//! The minimalization pass against a brute-force definition of minimality.

use std::time::{Duration, Instant};

use crate::decomposition::minimalize_triangulation;
use crate::elimination::minimal_triangulation::{Reach, cardinality_search};
use crate::elimination::{Order, decompose};
use crate::rng::search_stream;
use crate::{Graph, TreeDecomposition};

/// One adjacency list per vertex, built by completing every bag to a clique.
fn completion(decomposition: &TreeDecomposition) -> Vec<Vec<u32>> {
    let vertices = decomposition.num_vertices() as usize;
    let mut adjacency = vec![Vec::new(); vertices];
    for bag in decomposition.bags() {
        let bag = bag.vertices();
        for (position, &left) in bag.iter().enumerate() {
            for &right in &bag[position + 1..] {
                if !adjacency[left as usize].contains(&right) {
                    adjacency[left as usize].push(right);
                    adjacency[right as usize].push(left);
                }
            }
        }
    }
    for row in &mut adjacency {
        row.sort_unstable();
    }
    adjacency
}

fn adjacency_of(graph: &Graph) -> Vec<Vec<u32>> {
    let mut adjacency = vec![Vec::new(); graph.num_vertices() as usize];
    for &(left, right) in graph.edges() {
        if left != right && !adjacency[left as usize].contains(&right) {
            adjacency[left as usize].push(right);
            adjacency[right as usize].push(left);
        }
    }
    for row in &mut adjacency {
        row.sort_unstable();
    }
    adjacency
}

/// Whether a graph given as adjacency lists is chordal, by checking that the
/// ordering a maximum cardinality search produces is a perfect elimination
/// ordering.
fn is_chordal(adjacency: &[Vec<u32>]) -> bool {
    let selected = cardinality_search(adjacency, Reach::Neighbours, None)
        .expect("an unbounded search always finishes");
    let mut rank = vec![0usize; adjacency.len()];
    for (step, &vertex) in selected.iter().rev().enumerate() {
        rank[vertex as usize] = step;
    }
    for vertex in 0..adjacency.len() {
        let later: Vec<u32> = adjacency[vertex]
            .iter()
            .copied()
            .filter(|&other| rank[other as usize] > rank[vertex])
            .collect();
        for (position, &left) in later.iter().enumerate() {
            for &right in &later[position + 1..] {
                if !adjacency[left as usize].contains(&right) {
                    return false;
                }
            }
        }
    }
    true
}

fn remove_edge(adjacency: &[Vec<u32>], left: u32, right: u32) -> Vec<Vec<u32>> {
    let mut reduced = adjacency.to_vec();
    reduced[left as usize].retain(|&other| other != right);
    reduced[right as usize].retain(|&other| other != left);
    reduced
}

/// A random graph on `vertices` vertices where each pair is an edge with
/// probability `numerator / 16`.
fn random_graph(vertices: u32, numerator: u32, seed: u64) -> Graph {
    let mut rng = search_stream(seed);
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

#[test]
fn the_pass_never_widens_and_leaves_a_minimal_triangulation() {
    for seed in 0..40u64 {
        for numerator in [3, 6, 10] {
            let graph = random_graph(11, numerator, seed);
            let before = decompose(&graph, Order::MinDegree, seed, None)
                .expect("a deterministic order takes no weights");
            let after = minimalize_triangulation(before.clone(), &graph, None)
                .expect("the pass is given its own graph");
            after
                .validate(&graph)
                .expect("the pass returns a decomposition of the same graph");
            assert!(
                after.treewidth() <= before.treewidth(),
                "seed {seed}: the pass widened {} to {}",
                before.treewidth(),
                after.treewidth()
            );

            let filled = completion(&after);
            let original = adjacency_of(&graph);
            assert!(
                is_chordal(&filled),
                "seed {seed}: the result is not chordal"
            );
            for left in 0..graph.num_vertices() {
                for &right in &filled[left as usize] {
                    if right <= left || original[left as usize].contains(&right) {
                        continue;
                    }
                    assert!(
                        !is_chordal(&remove_edge(&filled, left, right)),
                        "seed {seed}: fill edge ({left}, {right}) could still be dropped"
                    );
                }
            }
        }
    }
}

#[test]
fn a_chordal_graph_keeps_its_decomposition() {
    // A path is chordal, so its min-degree decomposition adds no fill and the
    // pass has nothing to drop.
    let graph = Graph::new(8, (0..7).map(|vertex| (vertex, vertex + 1)));
    let before = decompose(&graph, Order::MinDegree, 0, None)
        .expect("a deterministic order takes no weights");
    let after = minimalize_triangulation(before.clone(), &graph, None)
        .expect("the pass is given its own graph");
    assert_eq!(after, before);
}

#[test]
fn the_pass_repeats() {
    let graph = random_graph(14, 5, 7);
    let before = decompose(&graph, Order::MinDegree, 7, None)
        .expect("a deterministic order takes no weights");
    let first = minimalize_triangulation(before.clone(), &graph, None)
        .expect("the pass is given its own graph");
    let second =
        minimalize_triangulation(before, &graph, None).expect("the pass is given its own graph");
    assert_eq!(first, second);
}

/// The pass under a budget, on a graph whose completion alone costs many times
/// the shortest budgets asked for here. The meter is armed, so the budget is a
/// work budget and the run is the same on any machine.
#[test]
fn a_budget_bounds_the_pass_and_still_returns_a_decomposition() {
    let graph = random_graph(320, 8, 3);
    let before = decompose(&graph, Order::MinDegree, 3, None)
        .expect("a deterministic order takes no weights");
    for budget_ms in [0, 1, 2, 4, 8, 16, 32, 64] {
        let guard = crate::meter::arm(Instant::now());
        let start = crate::meter::units_spent();
        let after = minimalize_triangulation(
            before.clone(),
            &graph,
            Some(Duration::from_millis(budget_ms)),
        )
        .expect("the pass is given its own graph");
        let spent = crate::meter::units_spent() - start;
        drop(guard);
        after
            .validate(&graph)
            .expect("the pass returns a decomposition of the same graph");
        assert!(
            after.treewidth() <= before.treewidth(),
            "budget {budget_ms} ms: the pass widened {} to {}",
            before.treewidth(),
            after.treewidth()
        );
        // Two milliseconds over the budget: the loops read the clock once a
        // millisecond's worth of work has been charged, and the rebuild after
        // the last read is charged for as well.
        let allowed = (budget_ms + 2) * crate::meter::UNITS_PER_MS;
        assert!(
            spent <= allowed,
            "budget {budget_ms} ms: the pass charged {spent} units, over {allowed}"
        );
    }
}

/// The shared completion keeps its rows and bag index from one call to the
/// next, so a second decomposition has to complete to what a fresh holder
/// would give it.
#[test]
fn completing_a_second_decomposition_starts_from_an_empty_completion() {
    let graph = Graph::new(6, [(0, 1), (1, 2), (2, 3), (3, 4), (4, 5), (5, 0)]);
    let wide = TreeDecomposition::new(&graph, [(0..6).collect::<Vec<u32>>()], [])
        .expect("one bag holding every vertex is a decomposition of any graph");
    let narrow = decompose(&graph, Order::MinDegree, 0, None)
        .expect("a deterministic order takes no weights");

    let mut reused = super::SharedCompletion::new(&graph);
    reused.complete(&wide);
    reused.complete(&narrow);

    let mut fresh = super::SharedCompletion::new(&graph);
    fresh.complete(&narrow);

    assert_eq!(reused.completion.rows, fresh.completion.rows);
}

#[test]
fn a_decomposition_of_another_graph_is_refused() {
    let graph = Graph::new(4, [(0, 1), (1, 2), (2, 3)]);
    let other = Graph::new(4, [(0, 2), (1, 3)]);
    let td = decompose(&graph, Order::MinDegree, 0, None)
        .expect("a deterministic order takes no weights");
    assert!(minimalize_triangulation(td, &other, None).is_err());
}

#[test]
fn a_completion_is_declined_above_the_vertex_cap() {
    assert!(super::completion_fits(92_672));
    assert!(!super::completion_fits(92_673));
    assert!(super::completion_fits(0));
    assert!(
        !super::completion_fits(usize::MAX),
        "the size itself must not overflow into a small one",
    );
}

#[test]
fn common_neighbourhood_symmetry_matches_full_scan_across_word_boundaries() {
    use std::cmp::Ordering;

    fn full_scan(graph: &super::Rows, left: usize, right: usize) -> (u64, Option<(usize, usize)>) {
        let mut common = Vec::new();
        super::intersect(graph.row(left), graph.row(right), &mut common);
        let size = common.len() as u64;
        for &member in &common {
            let index = member as usize;
            let block = index / 64;
            let mut below = None;
            let mut missing = None;
            for &other_u32 in &common {
                let other = other_u32 as usize;
                if other == index || graph.contains(index, other) {
                    continue;
                }
                match (other / 64).cmp(&block) {
                    Ordering::Less => {
                        below.get_or_insert(other);
                    }
                    Ordering::Equal => {
                        missing = Some(other);
                        break;
                    }
                    Ordering::Greater => {
                        missing = below.or(Some(other));
                        break;
                    }
                }
            }
            if let Some(other) = missing.or(below) {
                return (size, Some((index, other)));
            }
        }
        (size, None)
    }

    for seed in 0..8u64 {
        let graph = random_graph(140, 4, seed);
        let rows = super::Rows::of(&graph);
        let mut common = Vec::new();
        for &(u, v) in graph.edges().iter().step_by(7) {
            let actual = super::common_neighbourhood_is_clique(
                &rows,
                u as usize,
                v as usize,
                &mut common,
                None,
            );
            let expected = full_scan(&rows, u as usize, v as usize);
            assert_eq!(actual, expected, "seed={seed} edge=({u}, {v})");
        }
    }
}

#[test]
fn write_without_vertex_matches_naive_drop_across_reuse() {
    let graph = random_graph(40, 5, 17);
    let rows = super::Rows::of(&graph);
    let mut reused = super::Rows::default();
    for dropped in [0usize, 1, 19, 38, 39, 13, 0] {
        rows.write_without_vertex(dropped, &mut reused);
        let expected: Vec<Vec<u32>> = rows
            .rows
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != dropped)
            .map(|(_, row)| {
                row.iter()
                    .copied()
                    .filter(|&o| o as usize != dropped)
                    .map(|o| o - u32::from(o as usize > dropped))
                    .collect()
            })
            .collect();
        assert_eq!(reused.rows, expected, "dropped={dropped}");
    }
}
