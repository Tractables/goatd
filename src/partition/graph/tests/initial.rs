use crate::partition::common::BisectionStop;
use crate::partition::graph::csr::{CsrGraph, build_csr};
use crate::partition::graph::initial::{edge_cut, greedy_graph_growing};

/// Two partitions of one graph whose cuts differ by a single edge have to
/// score differently, because every caller picks between partitions with `<`.
#[test]
fn a_one_edge_difference_separates_two_partitions() {
    // 0 is adjacent to all of 1, 2, 3; 1 and 2 are also adjacent.
    let graph = build_csr(4, &[(0, 1), (0, 2), (0, 3), (1, 2)]);

    // Side 0 = {0}: all three of its edges cross.
    assert_eq!(edge_cut(&graph, &[0, 1, 1, 1]), 3);
    // Side 0 = {1, 2}: 1–2 stays inside, so only 0–1 and 0–2 cross.
    assert_eq!(edge_cut(&graph, &[1, 0, 0, 1]), 2);
}

/// The score is the summed *weight* of the cut edges — coarsening is what
/// produces weights above 1, and an odd total must survive intact.
#[test]
fn a_cut_edge_contributes_its_whole_weight() {
    let graph = CsrGraph {
        offsets: vec![0, 1, 2],
        neighbors: vec![1, 0],
        vertex_weights: vec![1, 1],
        edge_weights: vec![5, 5],
    };

    assert_eq!(edge_cut(&graph, &[0, 1]), 5);
    assert_eq!(edge_cut(&graph, &[0, 0]), 0);
}

#[test]
fn greedy_graph_growing_grows_connected_half_from_seed() {
    let path = build_csr(6, &[(0, 1), (1, 2), (2, 3), (3, 4), (4, 5)]);

    assert_eq!(
        greedy_graph_growing(&path, 0, &mut BisectionStop::new(None)),
        vec![0, 0, 0, 1, 1, 1]
    );
    assert_eq!(
        greedy_graph_growing(&path, 5, &mut BisectionStop::new(None)),
        vec![1, 1, 1, 0, 0, 0]
    );
}

#[test]
fn greedy_graph_growing_respects_vertex_weights_and_bisection_stop() {
    // Weighted 4-path: vertex weights [2, 1, 1, 2], total = 6, target = 3.
    // Growing from seed 0 reaches weight 3 after adding vertex 1 and stops.
    let weighted = CsrGraph {
        offsets: vec![0, 1, 3, 5, 6],
        neighbors: vec![1, 0, 2, 1, 3, 2],
        vertex_weights: vec![2, 1, 1, 2],
        edge_weights: vec![1; 6],
    };
    assert_eq!(
        greedy_graph_growing(&weighted, 0, &mut BisectionStop::new(None)),
        vec![0, 0, 1, 1]
    );

    // An already-expired stop halts growth before adding any vertex past seed.
    let epoch = std::time::Instant::now();
    let _meter = crate::meter::arm(epoch);
    let mut stop = BisectionStop::new(Some(epoch));
    let part = greedy_graph_growing(&weighted, 0, &mut stop);
    assert!(stop.stopped());
    assert_eq!(part, vec![0, 1, 1, 1]);
}
