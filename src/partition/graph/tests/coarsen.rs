use crate::partition::graph::coarsen::coarsen_one_level;
use crate::partition::graph::csr::{CsrGraph, build_csr};
use crate::rng::Xorshift64;

fn weighted_four_cycle() -> CsrGraph {
    // 4-cycle: heavy edges (0, 1) and (2, 3) of weight 10; light edges (0, 2)
    // and (1, 3) of weight 1.
    CsrGraph {
        offsets: vec![0, 2, 4, 6, 8],
        neighbors: vec![1, 2, 0, 3, 0, 3, 1, 2],
        vertex_weights: vec![1, 1, 1, 1],
        edge_weights: vec![10, 1, 10, 1, 1, 10, 1, 10],
    }
}

#[test]
fn coarsen_merges_parallel_edges_and_sums_weights() {
    let graph = weighted_four_cycle();
    let mut rng = Xorshift64::from_state(7);
    let level = coarsen_one_level(&graph, 0, &mut rng, None)
        .expect("four vertices contract into two heavy-edge pairs");

    assert_eq!(level.graph.num_vertices(), 2);
    assert_eq!(level.mapping[0], level.mapping[1]);
    assert_eq!(level.mapping[2], level.mapping[3]);
    assert_ne!(level.mapping[0], level.mapping[2]);
    assert_eq!(level.graph.vertex_weights, vec![2, 2]);
    assert_eq!(level.graph.neighbors(0), &[1]);
    assert_eq!(level.graph.neighbors(1), &[0]);
    // Both weight-1 cross edges (0, 2) and (1, 3) collapse into one weight-2 edge.
    assert_eq!(level.graph.edge_weights, vec![2, 2]);
}

#[test]
fn coarsen_declines_when_graph_below_floor_or_shrinks_too_little() {
    let path = build_csr(4, &[(0, 1), (1, 2), (2, 3)]);
    assert!(
        coarsen_one_level(&path, 4, &mut Xorshift64::from_state(1), None).is_none(),
        "must stop at or below min_vertices"
    );

    // 10 vertices with one edge: at most one pair matches (10 -> 9), failing
    // shrank_enough (9 < 10 * 9 / 10 is false).
    let mostly_isolated = build_csr(10, &[(0, 1)]);
    assert!(
        coarsen_one_level(&mostly_isolated, 0, &mut Xorshift64::from_state(2), None).is_none(),
        "must decline when contraction shrinks by at most 10%"
    );
}

#[test]
fn vcycle_coarsen_prefers_same_side_partner_over_heavier_cross_edge() {
    let graph = weighted_four_cycle();
    // Side 0 = {0, 2}, side 1 = {1, 3}. Same-side edges have weight 1 while
    // cross-side edges have weight 10; V-cycle matching must keep sides apart.
    let part = [0u8, 1, 0, 1];
    let level = coarsen_one_level(&graph, 0, &mut Xorshift64::from_state(11), Some(&part))
        .expect("four vertices contract into two same-side pairs");

    assert_eq!(level.graph.num_vertices(), 2);
    assert_eq!(level.mapping[0], level.mapping[2]);
    assert_eq!(level.mapping[1], level.mapping[3]);
    assert_ne!(level.mapping[0], level.mapping[1]);
    // Both weight-10 cross edges (0, 1) and (2, 3) merge into one weight-20 edge.
    assert_eq!(level.graph.edge_weights, vec![20, 20]);
}
