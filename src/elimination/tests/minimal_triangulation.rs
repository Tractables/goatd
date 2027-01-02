//! The two cardinality searches on graphs whose treewidth is known, the
//! perfect elimination ordering the plain search gives a chordal graph, and
//! both orderings' determinism.

use std::time::{Duration, Instant};

use crate::elimination::minimal_triangulation::{Reach, cardinality_search};
use crate::elimination::{Order, decompose};
use crate::tests::td_fixture::{clique_edges, grid_edges};
use crate::{Graph, TreeDecomposition};

/// A cycle on `n` vertices: treewidth 2.
fn cycle(n: u32) -> Graph {
    Graph::new(n, (0..n).map(|vertex| (vertex, (vertex + 1) % n)))
}

/// The `rows` by `columns` grid: treewidth `min(rows, columns)`.
fn grid(rows: u32, columns: u32) -> Graph {
    Graph::new(rows * columns, grid_edges(rows, columns))
}

/// The complete bipartite graph on `left` and `right` vertices: treewidth
/// `min(left, right)`.
fn complete_bipartite(left: u32, right: u32) -> Graph {
    let edges = (0..left).flat_map(|a| (0..right).map(move |b| (a, left + b)));
    Graph::new(left + right, edges)
}

/// A `k`-tree on `n` vertices: the first `k + 1` form a clique and every later
/// vertex joins the `k` before it. Chordal, of treewidth `k`.
fn k_tree(n: u32, k: u32) -> Graph {
    let mut edges = Vec::new();
    for vertex in 1..n {
        for earlier in vertex.saturating_sub(k)..vertex {
            edges.push((earlier, vertex));
        }
    }
    Graph::new(n, edges)
}

fn decomposed_by(graph: &Graph, order: Order<'_>) -> TreeDecomposition {
    let td = decompose(graph, order, 0, None).expect("a deterministic order takes no weights");
    td.validate(graph)
        .expect("the order produces a decomposition of its graph");
    td
}

fn minimal_triangulation(graph: &Graph) -> TreeDecomposition {
    decomposed_by(graph, Order::MinimalTriangulation)
}

fn maximum_cardinality(graph: &Graph) -> TreeDecomposition {
    decomposed_by(graph, Order::MaximumCardinality)
}

#[test]
fn cycle_is_triangulated_to_width_two() {
    // Every minimal triangulation of a cycle is a triangulation of the polygon
    // it bounds, whose maximal cliques are triangles.
    for n in [4, 7, 10, 25] {
        let graph = cycle(n);
        assert_eq!(minimal_triangulation(&graph).treewidth(), 2, "cycle of {n}");
    }
}

#[test]
fn grids_are_triangulated_near_their_treewidth() {
    // A minimal triangulation is one no fill edge can be dropped from, which is
    // not the same as a narrowest one, so the search can land a step above the
    // treewidth. The third case is such a graph. The widths are fixed because
    // the search reads no seed.
    for (rows, columns, expected) in [(3, 3, 3), (4, 4, 4), (3, 6, 4)] {
        let graph = grid(rows, columns);
        let width = minimal_triangulation(&graph).treewidth();
        assert!(
            width >= rows.min(columns),
            "the {rows}x{columns} grid has treewidth {}, and no decomposition is narrower",
            rows.min(columns)
        );
        assert_eq!(width, expected, "the {rows}x{columns} grid");
    }
}

#[test]
fn complete_bipartite_graphs_are_triangulated_near_their_treewidth() {
    for (left, right, expected) in [(2, 5, 2), (3, 3, 3), (3, 4, 4)] {
        let graph = complete_bipartite(left, right);
        let width = minimal_triangulation(&graph).treewidth();
        assert!(
            width >= left.min(right),
            "K_{left},{right} has treewidth {}, and no decomposition is narrower",
            left.min(right)
        );
        assert_eq!(width, expected, "K_{left},{right}");
    }
}

#[test]
fn a_complete_graph_needs_no_fill() {
    let n = 6;
    let graph = Graph::new(n, clique_edges(n));
    assert_eq!(minimal_triangulation(&graph).treewidth(), n - 1);
}

#[test]
fn the_order_repeats() {
    let graph = grid(5, 6);
    let first = minimal_triangulation(&graph);
    for seed in [0, 1, 12_345] {
        let again = decompose(&graph, Order::MinimalTriangulation, seed, None)
            .expect("a deterministic order takes no weights");
        assert_eq!(again, first, "MCS-M reads no seed, so every run agrees");
    }
}

#[test]
fn maximum_cardinality_search_orders_a_chordal_graph_perfectly() {
    // On a chordal graph the numbering read backwards is a perfect elimination
    // ordering: when a vertex leaves, the neighbours still present are already
    // a clique, so eliminating it adds no edge.
    for (n, k) in [(12, 3), (20, 4), (9, 1)] {
        let graph = k_tree(n, k);
        let adjacency = crate::adjacency::lists(&graph);
        let selected = cardinality_search(&adjacency, Reach::Neighbours, None)
            .expect("no deadline stops the search");
        assert_eq!(selected.len(), n as usize);
        let mut position = vec![0usize; n as usize];
        for (index, &vertex) in selected.iter().enumerate() {
            // The elimination order is the numbering reversed, so a higher
            // number leaves earlier.
            position[vertex as usize] = n as usize - index;
        }
        for (vertex, neighbours) in adjacency.iter().enumerate() {
            let later: Vec<u32> = neighbours
                .iter()
                .copied()
                .filter(|&other| position[other as usize] > position[vertex])
                .collect();
            for (index, &a) in later.iter().enumerate() {
                for &b in &later[index + 1..] {
                    assert!(
                        adjacency[a as usize].contains(&b),
                        "the {k}-tree on {n} vertices needs fill at {vertex}: {a} and {b}"
                    );
                }
            }
        }
    }
}

#[test]
fn maximum_cardinality_search_decomposes_a_chordal_graph_at_its_treewidth() {
    for (n, k) in [(12, 3), (20, 4), (9, 1)] {
        assert_eq!(maximum_cardinality(&k_tree(n, k)).treewidth(), k);
    }
}

#[test]
fn maximum_cardinality_search_decomposes_graphs_at_or_above_their_treewidth() {
    // The plain search adds whatever fill its numbering needs and promises no
    // minimality, so all that holds on a graph that is not chordal is that the
    // result is a decomposition and no narrower than the treewidth.
    for n in [4, 7, 25] {
        assert!(
            maximum_cardinality(&cycle(n)).treewidth() >= 2,
            "cycle of {n}"
        );
    }
    for (rows, columns) in [(3, 3), (4, 4), (3, 6)] {
        let width = maximum_cardinality(&grid(rows, columns)).treewidth();
        assert!(width >= rows.min(columns), "the {rows}x{columns} grid");
    }
    for (left, right) in [(2, 5), (3, 3), (3, 4)] {
        let width = maximum_cardinality(&complete_bipartite(left, right)).treewidth();
        assert!(width >= left.min(right), "K_{left},{right}");
    }
}

#[test]
fn the_maximum_cardinality_order_repeats() {
    let graph = grid(5, 6);
    let first = maximum_cardinality(&graph);
    for seed in [0, 1, 12_345] {
        let again = decompose(&graph, Order::MaximumCardinality, seed, None)
            .expect("a deterministic order takes no weights");
        assert_eq!(
            again, first,
            "maximum cardinality search reads no seed, so every run agrees"
        );
    }
}

/// Both reaches under a hard deadline, on a grid neither can number inside the
/// budgets asked for here. The meter is armed, so the budget is a work budget
/// and the run is the same on any machine.
#[test]
fn a_deadline_stops_either_reach_of_the_search() {
    let graph = grid(160, 160);
    let adjacency = crate::adjacency::lists(&graph);
    for (name, reach) in [
        ("maximum cardinality search", Reach::Neighbours),
        ("MCS-M", Reach::LowerPaths),
    ] {
        for budget_ms in [0, 1, 2, 4, 8] {
            let epoch = Instant::now();
            let guard = crate::meter::arm(epoch);
            let start = crate::meter::units_spent();
            let selected = cardinality_search(
                &adjacency,
                reach,
                Some(epoch + Duration::from_millis(budget_ms)),
            );
            let spent = crate::meter::units_spent() - start;
            drop(guard);
            assert!(
                selected.is_none(),
                "{name} at {budget_ms} ms: the search numbered the whole grid"
            );
            // Two milliseconds over the budget: the search reads the clock once
            // a millisecond's worth of work has been charged, and the step that
            // reads it has charged its own scan first.
            let allowed = (budget_ms + 2) * crate::meter::UNITS_PER_MS;
            assert!(
                spent <= allowed,
                "{name} at {budget_ms} ms: the search charged {spent} units, over {allowed}"
            );
        }
    }
    // Neither reach gives up on a graph it has the time for, so it is the
    // budget that stopped them above. A smaller grid, since MCS-M with no
    // deadline costs a walk of the graph per vertex.
    let small = crate::adjacency::lists(&grid(12, 12));
    for reach in [Reach::Neighbours, Reach::LowerPaths] {
        let selected = cardinality_search(
            &small,
            reach,
            Some(Instant::now() + Duration::from_secs(60)),
        )
        .expect("a minute is enough for a 144-vertex grid");
        assert_eq!(selected.len(), small.len());
    }
}

/// Plain MCS checks chordality in one pass: a graph is chordal iff the
/// reverse of an MCS numbering is a perfect elimination ordering.
fn is_chordal(adjacency: &[Vec<u32>]) -> bool {
    let n = adjacency.len();
    let selected =
        cardinality_search(adjacency, Reach::Neighbours, None).expect("unbounded MCS completes");
    let mut position = vec![0usize; n];
    for (index, &vertex) in selected.iter().enumerate() {
        position[vertex as usize] = n - index;
    }
    for (vertex, neighbours) in adjacency.iter().enumerate() {
        let later: Vec<u32> = neighbours
            .iter()
            .copied()
            .filter(|&other| position[other as usize] > position[vertex])
            .collect();
        for (i, &a) in later.iter().enumerate() {
            for &b in &later[i + 1..] {
                if !adjacency[a as usize].contains(&b) {
                    return false;
                }
            }
        }
    }
    true
}

/// Reference flat-scan MCS breaking ties by smallest vertex index, used to
/// verify the 64-vertex `run_max` block scanner across multiple blocks.
fn flat_mcs(adjacency: &[Vec<u32>]) -> Vec<u32> {
    let n = adjacency.len();
    let mut counts = vec![0u32; n];
    let mut numbered = vec![false; n];
    let mut selected = Vec::with_capacity(n);
    for _ in 0..n {
        let chosen = (0..n)
            .filter(|&v| !numbered[v])
            .max_by(|&a, &b| counts[a].cmp(&counts[b]).then_with(|| b.cmp(&a)))
            .expect("an unnumbered vertex exists");
        numbered[chosen] = true;
        selected.push(chosen as u32);
        for &nb in &adjacency[chosen] {
            if !numbered[nb as usize] {
                counts[nb as usize] += 1;
            }
        }
    }
    selected
}

#[test]
fn mcs_m_produces_a_minimal_triangulation() {
    let petersen_edges: Vec<(u32, u32)> = (0..5)
        .flat_map(|i| [(i, (i + 1) % 5), (5 + i, 5 + (i + 2) % 5), (i, 5 + i)])
        .collect();
    let cases = [
        ("C6", cycle(6)),
        ("C10", cycle(10)),
        ("grid3x3", grid(3, 3)),
        ("grid4x4", grid(4, 4)),
        ("grid3x5", grid(3, 5)),
        ("K3,4", complete_bipartite(3, 4)),
        ("petersen", Graph::new(10, petersen_edges)),
    ];

    for (name, graph) in cases {
        let adj = crate::adjacency::lists(&graph);
        let selected =
            cardinality_search(&adj, Reach::LowerPaths, None).expect("unbounded MCS-M completes");
        assert_eq!(selected.len(), adj.len(), "{name}: full numbering");

        let mut triangulated = adj.clone();
        let mut active = vec![true; adj.len()];
        let mut fill_edges = Vec::new();
        for &v in selected.iter().rev() {
            let nbrs: Vec<u32> = triangulated[v as usize]
                .iter()
                .copied()
                .filter(|&u| active[u as usize])
                .collect();
            active[v as usize] = false;
            for (i, &a) in nbrs.iter().enumerate() {
                for &b in &nbrs[i + 1..] {
                    if !triangulated[a as usize].contains(&b) {
                        triangulated[a as usize].push(b);
                        triangulated[b as usize].push(a);
                        fill_edges.push((a.min(b), a.max(b)));
                    }
                }
            }
        }
        assert!(
            !fill_edges.is_empty(),
            "{name} is non-chordal and must add fill edges"
        );
        assert!(
            is_chordal(&triangulated),
            "{name}: MCS-M triangulation must be chordal"
        );
        for &(a, b) in &fill_edges {
            let mut reduced = triangulated.clone();
            reduced[a as usize].retain(|&x| x != b);
            reduced[b as usize].retain(|&x| x != a);
            assert!(
                !is_chordal(&reduced),
                "{name}: dropping fill edge ({a}, {b}) left the triangulation chordal"
            );
        }
    }
}

#[test]
fn cardinality_search_matches_flat_scan_across_multiple_64_vertex_runs() {
    // 1. Chordal 4-tree spanning three 64-vertex `run_max` blocks (n = 150).
    let chordal = k_tree(150, 4);
    let chordal_adj = crate::adjacency::lists(&chordal);
    let mcs = cardinality_search(&chordal_adj, Reach::Neighbours, None).unwrap();
    assert_eq!(mcs, flat_mcs(&chordal_adj));
    assert!(is_chordal(&chordal_adj));

    // 2. Asymmetric 160-vertex graph spanning three `run_max` blocks with
    // highest degrees in block 2 (128..160), mid degrees in block 1 (64..128),
    // and sparse edges in block 0 (0..64) plus cross-block bridges.
    let mut edges = Vec::new();
    for v in 0..63u32 {
        edges.push((v, v + 1));
    }
    for v in 64..127u32 {
        edges.push((v, v + 1));
        if v + 2 < 128 {
            edges.push((v, v + 2));
        }
    }
    for u in 128..160u32 {
        for step in [1u32, 2, 3, 5] {
            let v = 128 + (u - 128 + step) % 32;
            if u < v {
                edges.push((u, v));
            }
        }
    }
    edges.extend([(0, 128), (32, 96), (63, 64), (100, 140), (127, 159)]);
    let asymmetric = Graph::new(160, edges);
    let asym_adj = crate::adjacency::lists(&asymmetric);

    assert_eq!(
        cardinality_search(&asym_adj, Reach::Neighbours, None).unwrap(),
        flat_mcs(&asym_adj)
    );
    let mcs_m = cardinality_search(&asym_adj, Reach::LowerPaths, None).unwrap();
    assert_eq!(mcs_m.len(), 160);
    let mut sorted = mcs_m;
    sorted.sort_unstable();
    assert_eq!(sorted, (0..160u32).collect::<Vec<u32>>());
}
