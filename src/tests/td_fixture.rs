//! The tree decompositions the construction tests run over, and the checks
//! every one of them makes on a decomposition.
//!
//! A decomposition is valid or not on the same terms whichever backend
//! produced it, and one implementation of that judgement is what keeps two
//! backends from being held to different standards.

use crate::graph::CanonicalEdges;
use crate::{Graph, TdBag, TreeDecomposition};

/// A named graph a decomposition test runs over: how many vertices it has, and
/// which pairs of them are joined.
pub(crate) type NamedGraph = (&'static str, u32, &'static [(u32, u32)]);

/// A named graph carrying its own treewidth, for the tests that hold a
/// decomposition of it to that bound.
pub(crate) type GraphAtItsWidth = (&'static str, u32, &'static [(u32, u32)], u32);

/// A `TreeDecomposition` built by hand. `tree_edges` names bags by index and
/// is undirected — each edge is recorded on both sides.
pub(crate) fn make_td(bags: Vec<Vec<u32>>, tree_edges: Vec<(usize, usize)>) -> TreeDecomposition {
    let num_vertices = bags
        .iter()
        .flatten()
        .copied()
        .max()
        .map_or(0, |vertex| vertex + 1);
    make_td_for(num_vertices, bags, tree_edges)
}

/// A hand-built decomposition with an explicit vertex universe, including
/// vertices deliberately absent from its bags.
pub(crate) fn make_td_for(
    num_vertices: u32,
    bags: Vec<Vec<u32>>,
    tree_edges: Vec<(usize, usize)>,
) -> TreeDecomposition {
    let mut adj = vec![Vec::new(); bags.len()];
    for &(a, b) in &tree_edges {
        adj[a].push(b);
        adj[b].push(a);
    }
    TreeDecomposition::from_parts(
        num_vertices,
        bags.into_iter().map(TdBag::new).collect(),
        adj,
    )
}

/// Everything a tree decomposition of a graph must satisfy: every vertex is in
/// some bag, every edge's two endpoints share one, and the running intersection
/// holds.
pub(crate) fn assert_valid_td(td: &TreeDecomposition, num_vertices: u32, edges: &[(u32, u32)]) {
    let graph = Graph::new(num_vertices, edges.iter().copied());
    td.validate(&graph)
        .unwrap_or_else(|error| panic!("invalid tree decomposition: {error}"));
}

/// A three-bag path decomposition of six vertices, sharing two vertices
/// across the first join and one across the second.
pub(crate) fn make_test_td() -> TreeDecomposition {
    make_td(
        vec![vec![0, 1, 2], vec![1, 2, 3], vec![3, 4, 5]],
        vec![(0, 1), (1, 2)],
    )
}

/// Edges of the `rows` by `columns` grid in row-major vertex order.
pub(crate) fn grid_edges(rows: u32, columns: u32) -> Vec<(u32, u32)> {
    let mut edges = Vec::new();
    for row in 0..rows {
        for column in 0..columns {
            let vertex = row * columns + column;
            if column + 1 < columns {
                edges.push((vertex, vertex + 1));
            }
            if row + 1 < rows {
                edges.push((vertex, vertex + columns));
            }
        }
    }
    edges
}

/// The `side` by `side` grid graph in row-major vertex order.
pub(crate) fn grid(side: u32) -> Graph {
    Graph::new(side * side, grid_edges(side, side))
}

/// Edges of the complete graph on `n` vertices in canonical `(u, v)` order.
pub(crate) fn clique_edges(n: u32) -> Vec<(u32, u32)> {
    (0..n)
        .flat_map(|u| ((u + 1)..n).map(move |v| (u, v)))
        .collect()
}

/// Put an edge list in the canonical form [`Graph::edges`] describes.
pub(crate) fn canonical_edges(edges: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    let mut canonical = CanonicalEdges::with_capacity(edges.len());
    for (u, v) in edges {
        canonical.push(u, v);
    }
    canonical.finish()
}
