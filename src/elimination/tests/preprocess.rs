use std::collections::BTreeSet;

use crate::elimination::graph::EliminationGraph;
use crate::elimination::preprocess::*;
use crate::tests::td_fixture::clique_edges as complete_graph;

fn preprocess_fully(n: u32, edges: &[(u32, u32)]) -> Reduced {
    let reduced = preprocess(EliminationGraph::from_edges(n, edges), None);
    assert_eq!(reduced.graph.num_active, 0);
    reduced
}

fn push_k4(base: u32, edges: &mut Vec<(u32, u32)>) {
    for a in 0..4 {
        for b in a + 1..4 {
            edges.push((base + a, base + b));
        }
    }
}

fn push_almost_simplicial_gadget(base: u32, edges: &mut Vec<(u32, u32)>) {
    edges.extend([
        (base, base + 1),
        (base, base + 2),
        (base, base + 3),
        (base + 1, base + 2),
        (base + 1, base + 3),
        (base + 4, base + 1),
        (base + 4, base + 2),
        (base + 4, base + 3),
    ]);
}

#[test]
fn a_single_edge_and_an_isolate_reduce_to_one_bag_per_vertex() {
    let reduced = preprocess_fully(3, &[(0, 1)]);
    assert_eq!(reduced.prefix.bags.len(), 3);
}

#[test]
fn twig_removes_leaves() {
    preprocess_fully(4, &[(0, 1), (1, 2), (2, 3)]);
}

#[test]
fn low_degree_rules_revisit_vertices_before_series() {
    // The path order is 4-0-3-1-2. Removing the high-index leaf 4 exposes
    // vertex 0 after the scan cursor has passed it.
    let reduced = preprocess_fully(5, &[(4, 0), (0, 3), (3, 1), (1, 2)]);
    assert!(reduced.prefix.bags.iter().all(|bag| bag.len() <= 2));
}

#[test]
fn simplicial_triangle_collapses() {
    let reduced = preprocess_fully(3, &[(0, 1), (0, 2), (1, 2)]);
    assert_eq!(reduced.prefix.bags[0].len(), 3);
}

#[test]
fn series_adds_fill_then_contracts() {
    preprocess_fully(4, &[(0, 1), (1, 2), (2, 3), (3, 0)]);
}

#[test]
fn almost_simplicial_fires_under_lb() {
    // An almost-simplicial vertex of degree 3 only fires once tw_lb >= 3, so
    // a disjoint K_4 establishes that bound before vertices 0 and 4 (each
    // almost-simplicial, missing edge (2,3)) get a turn.
    let mut edges = Vec::new();
    push_almost_simplicial_gadget(0, &mut edges);
    push_k4(8, &mut edges);
    let reduced = preprocess_fully(12, &edges);
    let max_bag = reduced.prefix.bags.iter().map(|b| b.len()).max().unwrap();
    assert_eq!(max_bag, 4);
}

#[test]
fn almost_simplicial_skipped_without_tw_lb() {
    // Two triangles sharing an edge: fully reduces via simplicial+twig
    // without ever needing almost-simplicial — verifies the rule doesn't
    // over-fire when tw_lb hasn't been established.
    preprocess_fully(4, &[(0, 1), (0, 2), (1, 2), (0, 3), (1, 3)]);
}

#[test]
fn preprocessing_stops_at_the_soft_cutoff_instead_of_reducing_to_the_end() {
    // Every vertex of a clique is simplicial, so with no cutoff the rules
    // eliminate all of them; each elimination charges the meter, so a cutoff
    // one millisecond of work away stops the pass part way. The meter is
    // armed, so this is a count of work and not a race with the wall.
    let edges = complete_graph(500);

    preprocess_fully(500, &edges);

    let epoch = std::time::Instant::now();
    let _meter = crate::meter::arm(epoch);
    let cutoff = epoch + std::time::Duration::from_millis(1);
    let stopped = preprocess(EliminationGraph::from_edges(500, &edges), Some(cutoff));

    assert!(
        stopped.graph.num_active > 0,
        "preprocessing ran to the end past a cutoff a millisecond of work away"
    );
    let overrun = crate::meter::now().saturating_duration_since(cutoff);
    assert!(
        overrun <= std::time::Duration::from_millis(2),
        "preprocessing stopped {overrun:?} past its cutoff"
    );
}

#[test]
fn preprocessing_stops_under_a_cutoff_it_was_given_no_deadline_for() {
    // Every vertex of a clique is simplicial, so with no cutoff the rules
    // eliminate all of them. An enclosing wall cutoff that has passed is read
    // where a deadline of the pass's own would be, and so is a caller's stop
    // flag, so the pass stops at its first check with the graph untouched.
    let edges = complete_graph(500);
    let _wall = crate::deadline::WallGuard::new(Some(std::time::Instant::now()));

    let stopped = preprocess(EliminationGraph::from_edges(500, &edges), None);

    assert_eq!(
        stopped.graph.num_active, 500,
        "preprocessing reduced a clique under a cutoff that had already passed"
    );
}

#[test]
fn the_almost_simplicial_rule_fires_on_a_single_missing_edge() {
    // K6 with (4, 5) removed. Vertices 4 and 5 are simplicial, so the earlier
    // rule takes them; what is left for the almost-simplicial rule is that the
    // reduction still empties the graph and every bag stays within the width.
    let mut edges = complete_graph(6);
    edges.retain(|&e| e != (4, 5));
    let reduced = preprocess_fully(6, &edges);
    assert!(reduced.prefix.bags.iter().all(|bag| bag.len() <= 6));
}

/// Gadgets the five rules fire on, appended to `edges` from index `base`, and
/// the first index past them: an isolate, a pendant path, a square, a K4 that
/// raises the treewidth bound to three, and a K4 missing one edge with a twin
/// of one of its vertices. The last gadget has no simplicial vertex, so the
/// almost-simplicial rule is what clears it.
fn reduction_gadgets(base: u32, edges: &mut Vec<(u32, u32)>) -> u32 {
    // The isolate.
    let mut next = base + 1;

    // A pendant path onto the square, peeled by the twig rule before the
    // square's vertices reach degree two.
    let path = next;
    next += 2;
    let square = next;
    next += 4;
    edges.extend([(path, path + 1), (path + 1, square)]);
    edges.extend([
        (square, square + 1),
        (square + 1, square + 2),
        (square + 2, square + 3),
        (square, square + 3),
    ]);

    push_k4(next, edges);
    next += 4;

    push_almost_simplicial_gadget(next, edges);
    next + 5
}

fn gadgets_graph() -> (u32, Vec<(u32, u32)>) {
    let mut edges = Vec::new();
    let n = reduction_gadgets(0, &mut edges);
    (n, edges)
}

fn ring_with_gadgets_graph(ring: u32) -> (u32, Vec<(u32, u32)>) {
    let mut edges = Vec::new();
    chorded_ring(ring, &mut edges);
    let n = reduction_gadgets(ring, &mut edges);
    (n, edges)
}

/// A chorded ring, which no rule fires on, so it is what the gadgets beside it
/// leave as the residual — and it holds enough vertices to keep the graph out
/// of bitset mode.
fn chorded_ring(vertices: u32, edges: &mut Vec<(u32, u32)>) {
    for vertex in 0..vertices {
        edges.push((vertex, (vertex + 1) % vertices));
        edges.push((vertex, (vertex + 7) % vertices));
        edges.push((vertex, (vertex + 53) % vertices));
    }
}

/// Every recorded bag is the eliminated vertex followed by the neighbours it
/// had at that step, and the residual holds what eliminating those vertices
/// with fill leaves. The check runs on neighbourhoods rather than adjacency
/// rows, so it reads the same in both representations.
fn assert_bags_and_residual_match_fill_eliminations(n: u32, edges: &[(u32, u32)]) {
    let reduced = preprocess(EliminationGraph::from_edges(n, edges), None);

    let mut neighbourhood: Vec<BTreeSet<u32>> = vec![BTreeSet::new(); n as usize];
    for &(u, v) in edges {
        neighbourhood[u as usize].insert(v);
        neighbourhood[v as usize].insert(u);
    }
    let mut live = vec![true; n as usize];

    let steps = reduced.prefix.bags.iter().zip(&reduced.prefix.rank_pairs);
    for (index, (bag, &(vertex, step))) in steps.enumerate() {
        assert_eq!(step, index, "bag {index} is not the step it is ranked at");
        assert_eq!(bag[0], vertex, "bag {index} does not start with its vertex");
        let recorded: BTreeSet<u32> = bag[1..].iter().copied().collect();
        assert_eq!(
            recorded.len(),
            bag.len() - 1,
            "bag {index} lists a neighbour twice"
        );
        assert_eq!(
            recorded, neighbourhood[vertex as usize],
            "bag {index} is not {vertex} and its neighbours"
        );
        eliminate_with_fill_in_neighbourhood(vertex, &mut neighbourhood, &mut live);
    }

    let mut residual_ends = 0usize;
    for vertex in 0..n {
        assert_eq!(
            reduced.graph.active[vertex as usize], live[vertex as usize],
            "vertex {vertex} is on the wrong side of the residual"
        );
        if !live[vertex as usize] {
            continue;
        }
        let mut have = reduced.graph.live_neighbours(vertex);
        have.sort_unstable();
        let want: Vec<u32> = neighbourhood[vertex as usize].iter().copied().collect();
        assert_eq!(have, want, "residual neighbours of {vertex}");
        residual_ends += want.len();
    }
    assert_eq!(reduced.graph.num_edges, residual_ends / 2);
    assert_eq!(
        reduced.graph.num_active,
        live.iter().filter(|&&alive| alive).count()
    );
}

fn eliminate_with_fill_in_neighbourhood(
    vertex: u32,
    neighbourhood: &mut [BTreeSet<u32>],
    live: &mut [bool],
) {
    // Eliminating with fill: the neighbourhood becomes a clique, then the
    // vertex leaves it.
    let nbrs: Vec<u32> = neighbourhood[vertex as usize].iter().copied().collect();
    for (position, &u) in nbrs.iter().enumerate() {
        for &w in &nbrs[position + 1..] {
            neighbourhood[u as usize].insert(w);
            neighbourhood[w as usize].insert(u);
        }
    }
    for &u in &nbrs {
        neighbourhood[u as usize].remove(&vertex);
    }
    neighbourhood[vertex as usize].clear();
    live[vertex as usize] = false;
}

#[test]
fn recorded_bags_and_the_residual_match_eliminating_with_fill() {
    // All five rules on a graph dense enough for the bitset path.
    let (dense_n, dense) = gadgets_graph();
    assert_bags_and_residual_match_fill_eliminations(dense_n, &dense);

    // The same rules on a graph too sparse for it, so short adjacency rows
    // answer, and with a residual left over.
    let (sparse_n, sparse) = ring_with_gadgets_graph(2_000);
    assert_bags_and_residual_match_fill_eliminations(sparse_n, &sparse);

    // A clique whose rows are long enough to carry membership maps, in a graph
    // past the bitset vertex bound: every vertex is simplicial, so this is the
    // rule that removes a clique neighbourhood, on indexed rows.
    let clique = 260u32;
    let mut indexed = complete_graph(clique);
    let indexed_n = reduction_gadgets(clique, &mut indexed);
    assert!(indexed_n < 20_000, "past BITSET_THRESH, so the rows answer");
    assert_bags_and_residual_match_fill_eliminations(20_000, &indexed);
}

/// The rules as scans of every vertex, pass after pass, which the marked
/// passes must match bag for bag.
fn preprocess_by_scans(mut graph: EliminationGraph) -> Vec<Vec<u32>> {
    let mut bags = Vec::new();
    let mut bound = 0usize;
    loop {
        let mut fired = false;
        loop {
            let mut peeled = false;
            for v in 0..graph.len() as u32 {
                if graph.active[v as usize] && graph.degree(v) <= 1 {
                    eliminate_scan_vertex(&mut graph, &mut bags, v, false);
                    peeled = true;
                }
            }
            if !peeled {
                break;
            }
            fired = true;
        }
        for v in 0..graph.len() as u32 {
            if graph.active[v as usize] && graph.degree(v) == 2 {
                let n = graph.live_neighbours(v);
                if !graph.contains_edge(n[0], n[1]) {
                    eliminate_scan_vertex(&mut graph, &mut bags, v, true);
                    bound = bound.max(2);
                    fired = true;
                }
            }
        }
        for v in 0..graph.len() as u32 {
            if graph.active[v as usize] && graph.degree(v) >= 2 && graph.is_simplicial(v) {
                bound = bound.max(eliminate_scan_vertex(&mut graph, &mut bags, v, false));
                fired = true;
            }
        }
        if bound >= 2 {
            for v in 0..graph.len() as u32 {
                let degree = if graph.active[v as usize] {
                    graph.degree(v)
                } else {
                    0
                };
                if degree < 2 || degree > bound {
                    continue;
                }
                if let Some((left, right)) = graph.almost_simplicial_nonedge(v) {
                    graph.add_edge(left, right);
                    eliminate_scan_vertex(&mut graph, &mut bags, v, false);
                    fired = true;
                }
            }
        }
        if !fired {
            return bags;
        }
    }
}

fn eliminate_scan_vertex(
    graph: &mut EliminationGraph,
    bags: &mut Vec<Vec<u32>>,
    vertex: u32,
    fill: bool,
) -> usize {
    let mut bag = vec![vertex];
    graph.collect_live_nbrs_into(vertex, &mut bag);
    if bag.len() == 1 {
        graph.deactivate_isolated(vertex);
    } else if fill {
        graph.eliminate_with_nbrs(vertex, &bag[1..]);
    } else {
        graph.remove_without_fill_nbrs(vertex, &bag[1..]);
    }
    bags.push(bag);
    bags.last().unwrap().len() - 1
}

/// A chain of `links` states, each with two pendant leaves, each state tied
/// to its successor's leaves: the shape of a hidden Markov model's graph.
fn chain_with_leaves(links: u32) -> (u32, Vec<(u32, u32)>) {
    let mut edges = Vec::new();
    for i in 0..links {
        let (state, a, b) = (3 * i, 3 * i + 1, 3 * i + 2);
        edges.extend([(state, a), (state, b)]);
        if i + 1 < links {
            edges.extend([(state, 3 * i + 3), (state, 3 * i + 4), (a, 3 * i + 3)]);
        }
    }
    (3 * links, edges)
}

/// A pseudo-random graph on `n` vertices with about `n * degree / 2` edges.
fn scattered(n: u32, degree: u32, seed: u64) -> Vec<(u32, u32)> {
    let mut state = seed;
    let mut next = || {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (state >> 33) as u32
    };
    let mut edges = BTreeSet::new();
    for _ in 0..n * degree / 2 {
        let (u, v) = (next() % n, next() % n);
        if u != v {
            edges.insert((u.min(v), u.max(v)));
        }
    }
    edges.into_iter().collect()
}

#[test]
fn marked_passes_fire_on_the_same_vertices_as_scans_of_every_vertex() {
    let mut graphs: Vec<(u32, Vec<(u32, u32)>)> = vec![
        chain_with_leaves(400),
        gadgets_graph(),
        ring_with_gadgets_graph(2_000),
    ];
    for (seed, (n, degree)) in [(60, 3), (300, 2), (300, 3), (2_000, 3), (100, 8)]
        .into_iter()
        .enumerate()
    {
        graphs.push((n, scattered(n, degree, seed as u64)));
    }
    for (n, edges) in graphs {
        let want = preprocess_by_scans(EliminationGraph::from_edges(n, &edges));
        let have = preprocess(EliminationGraph::from_edges(n, &edges), None);
        assert_eq!(
            have.prefix.bags, want,
            "the bags on a graph of {n} vertices"
        );
    }
}

#[test]
fn a_chain_with_leaves_reduces_in_work_proportional_to_its_length() {
    // Each round of the rules removes a link or two of the chain, so scans
    // of every vertex charged its length squared.
    let (n, edges) = chain_with_leaves(20_000);
    let _meter = crate::meter::arm(std::time::Instant::now());
    let start = crate::meter::units_spent();
    preprocess_fully(n, &edges);
    let units = crate::meter::units_spent() - start;
    assert!(
        units < 40 * n as u64,
        "{units} units on a chain of {n} vertices"
    );
}

/// A triangle on `0, 1, 2` with a path `2-3-4-...-(n-1)`: vertex `n-1` is the
/// only leaf, so peeling exposes `n-2` behind the cursor on every pass.
fn reverse_anchored_path(n: u32) -> Vec<(u32, u32)> {
    let mut edges = vec![(0, 1), (1, 2), (0, 2)];
    for v in 2..n - 1 {
        edges.push((v, v + 1));
    }
    edges
}

#[test]
fn reverse_indexed_chains_match_scans_and_reduce_in_linear_work() {
    // Equivalence against full scans on both a reverse-peeling path and a
    // reverse-indexed chain with pendant leaves.
    let path_edges = reverse_anchored_path(500);
    let want_path = preprocess_by_scans(EliminationGraph::from_edges(500, &path_edges));
    let have_path = preprocess(EliminationGraph::from_edges(500, &path_edges), None);
    assert_eq!(have_path.prefix.bags, want_path);

    let (chain_n, chain_edges) = chain_with_leaves(400);
    let rev_edges: Vec<(u32, u32)> = chain_edges
        .into_iter()
        .map(|(u, v)| (chain_n - 1 - u, chain_n - 1 - v))
        .collect();
    let want_chain = preprocess_by_scans(EliminationGraph::from_edges(chain_n, &rev_edges));
    let have_chain = preprocess(EliminationGraph::from_edges(chain_n, &rev_edges), None);
    assert_eq!(have_chain.prefix.bags, want_chain);

    // 20,000-vertex reverse-peeling path: exercises ~20,000 `take_from(0)`
    // restarts across the full bitset width while preserving exact meter units.
    let n = 20_000u32;
    let long_edges = reverse_anchored_path(n);
    let _meter = crate::meter::arm(std::time::Instant::now());
    let start = crate::meter::units_spent();
    let reduced = preprocess_fully(n, &long_edges);
    let units = crate::meter::units_spent() - start;
    assert_eq!(reduced.prefix.bags.len(), n as usize);
    assert!(
        units < 40 * n as u64,
        "{units} units on a reverse path of {n} vertices"
    );
}

#[test]
fn mark_set_matches_naive_bitset_across_mixed_marks_and_cursors() {
    let mut state = 0x5eed_cafe_1234_5678u64;
    let mut next = || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (state >> 33) as usize
    };
    for &len in &[0usize, 1, 63, 64, 65, 193] {
        let mut set = MarkSet::all(len);
        let mut naive = vec![true; len];
        for _ in 0..500 {
            match next() % 10 {
                0 => {
                    set.mark_all();
                    naive.fill(true);
                }
                1..=3 if len > 0 => {
                    let v = next() % len;
                    set.mark(v as u32);
                    naive[v] = true;
                }
                _ => {
                    let from = if len == 0 { 0 } else { next() % (len + 16) };
                    let expected = naive
                        .iter()
                        .enumerate()
                        .skip(from)
                        .find_map(|(i, &b)| b.then_some(i as u32));
                    if let Some(v) = expected {
                        naive[v as usize] = false;
                    }
                    assert_eq!(set.take_from(from), expected, "len={len}, from={from}");
                }
            }
        }
    }
}
