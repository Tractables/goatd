//! The stop flag ends a running solve and leaves the caller a decomposition,
//! except FlowCutter on its own stopped before it has one.
//!
//! The flag is process-wide, so this file holds exactly one test: a second one
//! running beside it would see a flag it did not set.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use goatd::decomposition::{
    FlowCutterConfig, FlowCutterSession,
    polishing::{self, Advance, Pause},
    vertex_rebuild,
};
use goatd::flowcutter::{self, Budget};
use goatd::partition::{
    GraphBisectionConfig, Hypergraph, HypergraphBisectionConfig, multilevel_graph_bisect,
    multilevel_hypergraph_bisect,
};
use goatd::portfolio::{PortfolioConfig, decompose};
use goatd::{Error, stop_flag};

mod common;
use common::{giant_bag, grid};

/// The same grid as a hypergraph, one two-pin hyperedge per edge.
fn grid_hypergraph(side: u32) -> Hypergraph {
    let mut hyperedges = Vec::new();
    for row in 0..side {
        for col in 0..side {
            let vertex = row * side + col;
            if col + 1 < side {
                hyperedges.push(vec![vertex, vertex + 1]);
            }
            if row + 1 < side {
                hyperedges.push(vec![vertex, vertex + side]);
            }
        }
    }
    Hypergraph::new(side * side, &hyperedges, None).expect("a grid is a hypergraph")
}

#[test]
fn a_set_stop_flag_returns_the_decomposition_found_so_far() {
    let graph = grid(60);
    let config = PortfolioConfig::standard_with_budget(Duration::from_secs(10));
    let weights = vec![1; graph.num_vertices() as usize];
    let small = grid(4);
    let small_tree = giant_bag(&small);
    let mut vertex_session = vertex_rebuild::Session::new(&small, small_tree.clone()).unwrap();
    let mut flow_session =
        FlowCutterSession::new(&small, small_tree, FlowCutterConfig::default()).unwrap();

    stop_flag().store(true, Ordering::Relaxed);
    let started = Instant::now();
    let result = decompose(&graph, &weights, 0, config);
    let elapsed = started.elapsed();
    // The bisection reads the flag too, and the public entry point answers a
    // stopped bisection with the index split rather than a panic.
    let bisection = multilevel_graph_bisect(&graph, GraphBisectionConfig::new(0.1, 7));
    let hypergraph_bisection =
        multilevel_hypergraph_bisect(&grid_hypergraph(60), HypergraphBisectionConfig::new(0.1, 7));
    // FlowCutter alone has nothing to hand back before its first
    // decomposition, and says so.
    let flowcutter_result = flowcutter::decompose(&graph, Budget::steps(200, 3));
    let vertex_stopped = matches!(
        vertex_session.advance(polishing::Budget::new(10)),
        Advance::Paused(Pause::Stopped)
    );
    let flow_stopped = matches!(
        flow_session.advance(polishing::Budget::new(10)),
        Advance::Paused(Pause::Stopped)
    );
    stop_flag().store(false, Ordering::Relaxed);

    assert!(
        vertex_stopped,
        "vertex_rebuild::Session must pause with Pause::Stopped when stop_flag is set",
    );
    assert!(
        flow_stopped,
        "FlowCutterSession must pause with Pause::Stopped when stop_flag is set",
    );

    assert!(
        matches!(flowcutter_result, Err(Error::NoDecomposition)),
        "a FlowCutter run stopped before its first decomposition is an error",
    );

    for (what, bisection) in [("graph", bisection), ("hypergraph", hypergraph_bisection)] {
        let bisection = bisection.expect("a stopped bisection is not an error");
        assert!(
            bisection.parts().contains(&0) && bisection.parts().contains(&1),
            "a stopped {what} bisection still names both sides",
        );
    }

    let td = result.expect("the portfolio still returns a decomposition");
    td.validate(&graph)
        .expect("the decomposition it returns is valid for the graph");
    assert!(
        elapsed < Duration::from_secs(5),
        "a stopped run returns well inside its budget, took {elapsed:?}",
    );
}
