//! The minimalization pass against a brute-force definition of minimality.

use std::time::{Duration, Instant};

use crate::decomposition::minimalize_triangulation;
use crate::elimination::minimal_triangulation::{Reach, cardinality_search};
use crate::elimination::{Order, decompose};
use crate::rng::search_stream;
use crate::{Graph, TreeDecomposition};

impl super::BitMatrix {
    pub(super) fn to_lists(&self) -> Vec<Vec<u32>> {
        use super::Adjacency;
        (0..self.num_vertices())
            .map(|vertex| {
                let mut list = Vec::new();
                Self::members(self.row(vertex), &mut list);
                list
            })
            .collect()
    }
}

impl super::Rows {
    pub(super) fn to_lists(&self) -> Vec<Vec<u32>> {
        self.rows.clone()
    }
}

impl super::SharedCompletion {
    pub(super) fn new_dense(graph: &Graph) -> Self {
        Self(super::SharedCompletionInner::Dense(
            super::SharedState::new(graph),
        ))
    }

    pub(super) fn new_sparse(graph: &Graph) -> Self {
        Self(super::SharedCompletionInner::Sparse(
            super::SharedState::new(graph),
        ))
    }

    pub(super) fn witnesses(&self) -> &super::FillWitnesses {
        match &self.0 {
            super::SharedCompletionInner::Dense(state) => &state.witnesses,
            super::SharedCompletionInner::Sparse(state) => &state.witnesses,
        }
    }

    pub(super) fn completion_contains(&self, left: usize, right: usize) -> bool {
        match &self.0 {
            super::SharedCompletionInner::Dense(state) => state.completion.contains(left, right),
            super::SharedCompletionInner::Sparse(state) => state.completion.contains(left, right),
        }
    }

    pub(super) fn completion_lists(&self) -> Vec<Vec<u32>> {
        match &self.0 {
            super::SharedCompletionInner::Dense(state) => state.completion.to_lists(),
            super::SharedCompletionInner::Sparse(state) => state.completion.to_lists(),
        }
    }

    pub(super) fn check_common_clique(
        &self,
        left: usize,
        right: usize,
    ) -> (u64, Option<(usize, usize)>, Vec<u32>) {
        use super::Adjacency;
        match &self.0 {
            super::SharedCompletionInner::Dense(state) => {
                let mut common_bits = Vec::new();
                let (size, witness) = state.completion.common_neighbourhood_is_clique(
                    left,
                    right,
                    &mut common_bits,
                    None,
                );
                let mut members = Vec::new();
                super::BitMatrix::members(&common_bits, &mut members);
                (size, witness, members)
            }
            super::SharedCompletionInner::Sparse(state) => {
                let mut members = Vec::new();
                let (size, witness) = state.completion.common_neighbourhood_is_clique(
                    left,
                    right,
                    &mut members,
                    None,
                );
                (size, witness, members)
            }
        }
    }
}

fn minimalize_at_with<A: super::Adjacency>(
    decomposition: TreeDecomposition,
    graph: &Graph,
    deadline: Option<Instant>,
) -> TreeDecomposition {
    match super::minimalization_candidate_with::<A>(&decomposition, graph, deadline) {
        Some(rebuilt) if rebuilt.quality_key() < decomposition.quality_key() => rebuilt,
        _ => decomposition,
    }
}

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

/// The shared completion keeps its buffers from one call to the next, so a
/// second decomposition has to complete to what a fresh holder would give it.
#[test]
fn completing_a_second_decomposition_starts_from_an_empty_completion() {
    let graph = Graph::new(6, [(0, 1), (1, 2), (2, 3), (3, 4), (4, 5), (5, 0)]);
    let wide = TreeDecomposition::new(&graph, [(0..6).collect::<Vec<u32>>()], [])
        .expect("one bag holding every vertex is a decomposition of any graph");
    let narrow = decompose(&graph, Order::MinDegree, 0, None)
        .expect("a deterministic order takes no weights");

    for (mut reused, mut fresh) in [
        (
            super::SharedCompletion::new_dense(&graph),
            super::SharedCompletion::new_dense(&graph),
        ),
        (
            super::SharedCompletion::new_sparse(&graph),
            super::SharedCompletion::new_sparse(&graph),
        ),
    ] {
        reused.complete(&wide);
        reused.complete(&narrow);
        fresh.complete(&narrow);
        assert_eq!(reused.completion_lists(), fresh.completion_lists());
    }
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
fn bitmatrix_threshold_and_large_sparse_rows_path() {
    assert!(super::uses_bitmatrix(0));
    assert!(super::uses_bitmatrix(5_761));
    assert!(!super::uses_bitmatrix(5_762));
    assert!(!super::uses_bitmatrix(5_792));
    assert!(!super::uses_bitmatrix(47_000));
    assert!(!super::uses_bitmatrix(usize::MAX));
    assert!(
        5_761 * 5_761usize.div_ceil(64) * std::mem::size_of::<u64>() <= super::BITMATRIX_MAX_BYTES
    );
    assert!(
        5_762 * 5_762usize.div_ceil(64) * std::mem::size_of::<u64>() > super::BITMATRIX_MAX_BYTES
    );

    // A 6,000-vertex path exceeds the 4 MiB bit-matrix cap and runs on sparse
    // neighbour lists; minimalizing overlapping width-3 bags drops all fill
    // edges back to width 1 with small memory.
    let n = 6_000u32;
    assert!(!super::uses_bitmatrix(n as usize));
    let graph = Graph::new(n, (0..n - 1).map(|v| (v, v + 1)));
    let bags: Vec<Vec<u32>> = (0..n - 3).map(|i| vec![i, i + 1, i + 2, i + 3]).collect();
    let tree_edges: Vec<(usize, usize)> = (0..bags.len() - 1).map(|i| (i, i + 1)).collect();
    let wide = TreeDecomposition::new(&graph, bags, tree_edges)
        .expect("overlapping path bags form a valid decomposition");
    assert_eq!(wide.treewidth(), 3);

    let narrowed = minimalize_triangulation(wide, &graph, None)
        .expect("sparse 6,000-vertex path minimalizes cleanly");
    narrowed
        .validate(&graph)
        .expect("minimalized decomposition stays valid");
    assert_eq!(narrowed.treewidth(), 1);
}

#[test]
fn common_neighbourhood_symmetry_matches_full_scan_across_word_boundaries() {
    use std::cmp::Ordering;

    use super::Adjacency;

    fn full_scan(graph: &super::Rows, left: usize, right: usize) -> (u64, Option<(usize, usize)>) {
        let mut common = Vec::new();
        super::rows::intersect(graph.row(left), graph.row(right), &mut common);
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
        let bits = super::BitMatrix::of(&graph);
        let mut common_rows = Vec::new();
        let mut common_bits = Vec::new();
        for &(u, v) in graph.edges().iter().step_by(7) {
            let expected = full_scan(&rows, u as usize, v as usize);
            let actual_rows =
                rows.common_neighbourhood_is_clique(u as usize, v as usize, &mut common_rows, None);
            let actual_bits =
                bits.common_neighbourhood_is_clique(u as usize, v as usize, &mut common_bits, None);
            assert_eq!(actual_rows, expected, "rows seed={seed} edge=({u}, {v})");
            assert_eq!(actual_bits, expected, "bits seed={seed} edge=({u}, {v})");
            if let Some(pair) = expected.1 {
                let hinted_rows = rows.common_neighbourhood_is_clique(
                    u as usize,
                    v as usize,
                    &mut common_rows,
                    Some(pair),
                );
                let hinted_bits = bits.common_neighbourhood_is_clique(
                    u as usize,
                    v as usize,
                    &mut common_bits,
                    Some(pair),
                );
                assert_eq!(hinted_rows, expected);
                assert_eq!(hinted_bits, expected);
            }
        }
    }
}

#[test]
fn write_without_vertex_matches_naive_drop_across_reuse() {
    use super::Adjacency;

    let mut reused_rows = super::Rows::default();
    let mut reused_bits = super::BitMatrix::default();
    for vertices in [1u32, 2, 40, 63, 64, 65, 128, 129, 140] {
        let graph = random_graph(vertices, 5, 17 + u64::from(vertices));
        let rows = super::Rows::of(&graph);
        let bits = super::BitMatrix::of(&graph);
        let n = vertices as usize;
        let mut drops = vec![0, n - 1];
        for candidate in [1, 19, 62, 63, 64, 65, 127, 128, n / 2] {
            if candidate < n && !drops.contains(&candidate) {
                drops.push(candidate);
            }
        }
        drops.push(0);
        for dropped in drops {
            rows.write_without_vertex(dropped, &mut reused_rows);
            bits.write_without_vertex(dropped, &mut reused_bits);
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
            assert_eq!(reused_rows.rows, expected, "rows n={n} dropped={dropped}");
            assert_eq!(
                reused_bits.to_lists(),
                expected,
                "bits n={n} dropped={dropped}"
            );
        }
    }
}

fn bags_and_edges(td: &TreeDecomposition) -> (Vec<Vec<u32>>, Vec<(usize, usize)>) {
    (
        td.bags().iter().map(|b| b.vertices().to_vec()).collect(),
        td.tree_edges().collect(),
    )
}

fn assert_minimalize_parity(
    label: &str,
    graph: &Graph,
    start: &TreeDecomposition,
    budget: Option<Duration>,
) {
    let run_dense = || {
        let now = Instant::now();
        let guard = crate::meter::arm(now);
        let deadline = budget.map(|b| now + b);
        let before = crate::meter::units_spent();
        let out = minimalize_at_with::<super::BitMatrix>(start.clone(), graph, deadline);
        let spent = crate::meter::units_spent() - before;
        drop(guard);
        (out, spent)
    };
    let run_sparse = || {
        let now = Instant::now();
        let guard = crate::meter::arm(now);
        let deadline = budget.map(|b| now + b);
        let before = crate::meter::units_spent();
        let out = minimalize_at_with::<super::Rows>(start.clone(), graph, deadline);
        let spent = crate::meter::units_spent() - before;
        drop(guard);
        (out, spent)
    };

    let (dense, dense_units) = run_dense();
    let (sparse, sparse_units) = run_sparse();
    assert_eq!(
        bags_and_edges(&dense),
        bags_and_edges(&sparse),
        "{label}: bags or tree edges diverged"
    );
    assert_eq!(dense, sparse, "{label}: decomposition diverged");
    assert_eq!(
        dense_units, sparse_units,
        "{label}: meter units diverged ({dense_units} vs {sparse_units})"
    );
}

#[test]
fn bitmatrix_and_rows_minimalize_triangulation_parity() {
    let mut cases: Vec<(String, Graph, bool)> = vec![
        ("empty".into(), Graph::new(0, []), false),
        ("singleton".into(), Graph::new(1, []), false),
        ("isolated_8".into(), Graph::new(8, []), true),
        (
            "path_20".into(),
            Graph::new(20, (0..19).map(|v| (v, v + 1))),
            true,
        ),
        (
            "complete_10".into(),
            Graph::new(10, (0..10).flat_map(|u| (u + 1..10).map(move |v| (u, v)))),
            true,
        ),
        (
            "complete_65".into(),
            Graph::new(65, (0..65).flat_map(|u| (u + 1..65).map(move |v| (u, v)))),
            false,
        ),
        (
            "cycle_70".into(),
            Graph::new(70, (0..70).map(|v| (v, (v + 1) % 70))),
            false,
        ),
        (
            "disconnected_75".into(),
            Graph::new(
                75,
                (0..15)
                    .map(|v| (v, (v + 1) % 15))
                    .chain((20..30).flat_map(|u| (u + 1..30).map(move |v| (u, v))))
                    .chain((40..74).map(|v| (v, v + 1))),
            ),
            false,
        ),
    ];

    // Grid 8x9 = 72 vertices (crosses a 64-bit word boundary).
    cases.push((
        "grid_8x9".into(),
        Graph::new(
            72,
            (0..72u32).flat_map(|v| {
                [
                    (v % 9 + 1 < 9).then_some((v, v + 1)),
                    (v / 9 + 1 < 8).then_some((v, v + 9)),
                ]
                .into_iter()
                .flatten()
            }),
        ),
        false,
    ));

    // 45 randomized graphs across sparse, medium, dense, and word-boundary sizes.
    for seed in 0..45u64 {
        let vertices = match seed % 5 {
            0 => 12,
            1 => 25,
            2 => 64,
            3 => 65,
            _ => 90,
        };
        let numerator = match seed % 4 {
            0 => 2,
            1 => 5,
            2 => 9,
            _ => 13,
        };
        cases.push((
            format!("random_n{vertices}_d{numerator}_s{seed}"),
            random_graph(vertices, numerator, 1_000 + seed),
            vertices <= 25,
        ));
    }

    for (label, graph, include_clique_seed) in &cases {
        let mut seeds = vec![
            (
                "min_degree",
                decompose(graph, Order::MinDegree, 0, None).unwrap(),
            ),
            (
                "min_fill",
                decompose(graph, Order::MinFill, 0, None).unwrap(),
            ),
        ];
        if *include_clique_seed && graph.num_vertices() > 0 {
            seeds.push((
                "single_bag",
                TreeDecomposition::new(graph, [(0..graph.num_vertices()).collect::<Vec<_>>()], [])
                    .unwrap(),
            ));
        }
        for (seed_name, seed) in seeds {
            assert_minimalize_parity(&format!("{label}/{seed_name}"), graph, &seed, None);
        }
    }

    // Metered-budget mid-pass parity across 3 words (n = 140).
    let budgeted_graph = random_graph(140, 8, 99);
    let budgeted_start = decompose(&budgeted_graph, Order::MinDegree, 99, None).unwrap();
    for budget_ms in [0, 1, 2, 4, 8, 16, 32] {
        assert_minimalize_parity(
            &format!("budget_{budget_ms}ms"),
            &budgeted_graph,
            &budgeted_start,
            Some(Duration::from_millis(budget_ms)),
        );
    }
}
