//! Shared graph fixtures and decomposition helpers for integration tests.

#![allow(dead_code)]

use goatd::{Graph, TreeDecomposition};

/// A `side` by `side` grid graph on `side * side` vertices.
pub fn grid(side: u32) -> Graph {
    rect_grid(side, side)
}

/// A `rows` by `cols` grid graph on `rows * cols` vertices.
pub fn rect_grid(rows: u32, cols: u32) -> Graph {
    let mut edges = Vec::new();
    for row in 0..rows {
        for col in 0..cols {
            let vertex = row * cols + col;
            if col + 1 < cols {
                edges.push((vertex, vertex + 1));
            }
            if row + 1 < rows {
                edges.push((vertex, vertex + cols));
            }
        }
    }
    Graph::new(rows * cols, edges)
}

/// A path graph on `n` vertices (`0 - 1 - ... - (n - 1)`).
pub fn path(n: u32) -> Graph {
    Graph::new(n, (0..n.saturating_sub(1)).map(|v| (v, v + 1)))
}

/// A cycle graph on `n` vertices (`0 - 1 - ... - (n - 1) - 0`).
pub fn cycle(n: u32) -> Graph {
    Graph::new(n, (0..n).map(|v| (v, (v + 1) % n)))
}

/// A single-bag decomposition containing every vertex of `graph`.
pub fn giant_bag(graph: &Graph) -> TreeDecomposition {
    TreeDecomposition::new(graph, [(0..graph.num_vertices()).collect::<Vec<_>>()], []).unwrap()
}

/// Each bag's vertices sorted ascending, in bag order.
pub fn bag_sets(decomposition: &TreeDecomposition) -> Vec<Vec<u32>> {
    decomposition
        .bags()
        .iter()
        .map(|bag| {
            let mut vertices = bag.vertices().to_vec();
            vertices.sort_unstable();
            vertices
        })
        .collect()
}
