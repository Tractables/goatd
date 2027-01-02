//! Tests of the graph partitioner's private scoring representation.

mod coarsen;
mod initial;
mod refine_fm;

use super::csr::build_csr;
use super::{MAX_BISECTION_EDGES, validate_size};
use crate::Error;

#[test]
fn csr_size_guard_bounds_the_directed_arc_count() {
    validate_size(MAX_BISECTION_EDGES).expect("the documented edge limit is inclusive");
    assert!(matches!(
        validate_size(MAX_BISECTION_EDGES + 1),
        Err(Error::TooLarge(_))
    ));
}

#[test]
fn build_csr_sorts_each_row_and_collapses_repeats_and_self_loops() {
    // Vertex 3 is isolated, (0, 1) appears twice in both directions, and
    // (2, 2) is a self-loop: none of the three may reach the adjacency.
    let graph = build_csr(4, &[(1, 0), (0, 1), (2, 2), (0, 2), (1, 0)]);
    assert_eq!(graph.num_vertices(), 4);
    assert_eq!(graph.neighbors(0), &[1, 2]);
    assert_eq!(graph.neighbors(1), &[0]);
    assert_eq!(graph.neighbors(2), &[0]);
    assert!(graph.neighbors(3).is_empty());
    assert_eq!(graph.edge_weights.len(), graph.neighbors.len());
    assert!(graph.edge_weights.iter().all(|&w| w == 1));
    assert_eq!(graph.vertex_weights, vec![1; 4]);
}

#[test]
fn build_csr_on_a_graph_with_no_edges_gives_every_vertex_an_empty_row() {
    let graph = build_csr(3, &[]);
    assert_eq!(graph.offsets, vec![0, 0, 0, 0]);
    assert!(graph.neighbors.is_empty());
}

#[test]
fn a_stop_during_a_vcycle_preserves_the_completed_first_pass() {
    use std::time::{Duration, Instant};

    use super::FmScratch;
    use crate::partition::common::BisectionStop;
    use crate::partition::common::multilevel::{
        max_vcycles, multilevel_bisect_once, multilevel_pass,
    };
    use crate::rng::{bisector_stream, restart_seed};

    // 20x20 grid (400 vertices, max_vcycles = 4).
    let side = 20u32;
    let mut edges = Vec::new();
    for r in 0..side {
        for c in 0..side {
            let v = r * side + c;
            if c + 1 < side {
                edges.push((v, v + 1));
            }
            if r + 1 < side {
                edges.push((v, v + side));
            }
        }
    }
    let graph = build_csr((side * side) as usize, &edges);
    let seed = restart_seed(7, 0);

    // Measure Pass 0 alone under the work meter.
    let epoch = Instant::now();
    let _meter = crate::meter::arm(epoch);
    let before = crate::meter::units_spent();
    let pass0_part = multilevel_pass(
        &graph,
        None,
        &mut bisector_stream(seed),
        0.2,
        &mut FmScratch::new(),
        &mut BisectionStop::new(None),
    );
    let pass0_units = crate::meter::units_spent() - before;

    // Align pre-charge so Pass 0 ends 1 unit before the deadline and V-cycle 0
    // crosses it immediately.
    let unit_ms = crate::meter::UNITS_PER_MS;
    let pre = unit_ms - 1 - (pass0_units % unit_ms);
    let stop_ms = (pre + pass0_units) / unit_ms + 1;

    let epoch2 = Instant::now();
    let _meter2 = crate::meter::arm(epoch2);
    crate::meter::charge(pre);
    let mut stop = BisectionStop::new(Some(epoch2 + Duration::from_millis(stop_ms)));
    let num_vcycles = max_vcycles(graph.num_vertices());
    let kept = multilevel_bisect_once(
        &graph,
        num_vcycles,
        &mut bisector_stream(seed),
        0.2,
        &mut FmScratch::new(),
        &mut stop,
    );
    assert!(stop.stopped(), "fixture must hit stop during the V-cycle");
    assert_eq!(kept, Some(pass0_part));

    // A stop during Pass 0 still returns None.
    let mut immediate = BisectionStop::new(Some(epoch2));
    let aborted = multilevel_bisect_once(
        &graph,
        num_vcycles,
        &mut bisector_stream(seed),
        0.2,
        &mut FmScratch::new(),
        &mut immediate,
    );
    assert!(immediate.stopped());
    assert_eq!(aborted, None);
}
