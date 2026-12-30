//! The shared elimination loop and its width bound.

use crate::Graph;
use crate::elimination::execution::{
    ElimExit, ElimSink, ElimStop, eliminate_in_order, exceeds_width_bound,
};
use crate::elimination::graph::EliminationGraph;
use crate::elimination::{Order, Prepared, RunConfig, RunOutcome};

#[test]
fn an_in_order_run_stops_at_the_width_bound_before_adding_fill() {
    // A star: eliminating the hub first would make its leaves a clique, a
    // fill quadratic in the degree that a run past the bound never uses.
    let leaves = 64u32;
    let edges: Vec<(u32, u32)> = (1..=leaves).map(|leaf| (0, leaf)).collect();
    let mut graph = EliminationGraph::from_edges(leaves + 1, &edges);
    let mut bags = Vec::new();
    let mut ranks = Vec::new();
    let mut sink = ElimSink::new(&mut bags, &mut ranks, 0);
    let stop = ElimStop {
        soft_deadline: None,
        hard_deadline: None,
        width_bound: Some(2),
    };

    let exit = eliminate_in_order(&mut graph, 0..=leaves, &mut sink, stop);

    assert_eq!(exit, ElimExit::WidthLimitExceeded);
    assert!(bags.is_empty(), "no bag past the bound is recorded");
    assert!(graph.active[0], "the hub is not eliminated");
    assert_eq!(graph.num_edges, leaves as usize, "no fill edge is added");
    for leaf in 1..=leaves {
        assert_eq!(graph.degree(leaf), 1);
    }
}

#[test]
fn exceeds_width_bound_handles_zero_and_u32_max() {
    assert!(!exceeds_width_bound(0, Some(0)));
    assert!(!exceeds_width_bound(1, Some(0)));
    assert!(exceeds_width_bound(2, Some(0)));
    assert!(!exceeds_width_bound(1, Some(u32::MAX)));
    assert!(!exceeds_width_bound(100, Some(u32::MAX)));
    assert!(!exceeds_width_bound(usize::MAX, None));
}

#[test]
fn prepared_run_accepts_u32_max_width_bound() {
    let graph = Graph::new(4, vec![(0, 1), (0, 2), (0, 3), (1, 2), (1, 3), (2, 3)]);
    let config = RunConfig::default().with_width_bound(Some(u32::MAX));

    let RunOutcome::Completed(td) = Prepared::new(&graph, None)
        .unwrap()
        .run(Order::MinFill, 0, config)
        .unwrap()
    else {
        panic!("u32::MAX width bound should not abort Prepared::run");
    };
    td.validate(&graph).unwrap();

    let RunOutcome::Completed(unreduced_td) = Prepared::unreduced(&graph)
        .run(Order::MinFill, 0, config)
        .unwrap()
    else {
        panic!("u32::MAX width bound should not abort Prepared::unreduced");
    };
    unreduced_td.validate(&graph).unwrap();
}
