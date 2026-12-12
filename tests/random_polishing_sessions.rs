//! Both polishing sessions driven by random accept, reject and drop decisions
//! and small step budgets: every proposal's candidate is a valid decomposition,
//! accepting makes it the incumbent, rejecting keeps the incumbent, and the
//! tree the session ends with is valid.

use goatd::decomposition::{
    FlowCutterConfig, FlowCutterSession,
    polishing::{Advance, Budget},
    vertex_rebuild,
};
use goatd::elimination::{Order, decompose};
use goatd::{Graph, TreeDecomposition};

#[path = "sweep/common.rs"]
mod common;

fn start(graph: &Graph, rng: &mut common::Rng) -> TreeDecomposition {
    if rng.below(3) == 0 {
        let all: Vec<u32> = (0..graph.num_vertices()).collect();
        TreeDecomposition::new(graph, [all], []).unwrap()
    } else {
        decompose(graph, Order::MinDegree, rng.below(100), None).unwrap()
    }
}

/// One decision on an outstanding proposal: 0 accept, 1 reject, 2 drop.
macro_rules! decide {
    ($label:expr, $graph:expr, $rng:expr, $proposal:expr, $incumbent:expr) => {{
        let candidate = $proposal.candidate().clone();
        candidate
            .validate($graph)
            .unwrap_or_else(|error| panic!("{}: invalid candidate: {error}", $label));
        assert_eq!(
            $proposal.current().to_td(),
            $incumbent.to_td(),
            "{}: proposal's current",
            $label
        );
        match $rng.below(3) {
            0 => {
                $proposal.accept();
                Some(candidate)
            }
            1 => {
                $proposal.reject();
                None
            }
            _ => {
                drop($proposal);
                None
            }
        }
    }};
}

#[test]
fn sessions_survive_random_decisions() {
    let mut rng = common::Rng(0x5eed_1212_000c);
    for round in 0..150 {
        let graph = common::random_graph(&mut rng, 30);

        let tree = start(&graph, &mut rng);
        let mut session = vertex_rebuild::Session::new(&graph, tree.clone()).unwrap();
        let mut incumbent = tree;
        for step in 0..200 {
            let label = format!("round {round} vertex step {step}");
            let budget = Budget::new(rng.below(40));
            match session.advance(budget) {
                Advance::Proposal(proposal) => {
                    if let Some(accepted) = decide!(label, &graph, rng, proposal, incumbent) {
                        incumbent = accepted;
                    }
                }
                Advance::Paused(_) => {}
                Advance::Exhausted => break,
                _ => {}
            }
            assert_eq!(
                session.current().to_td(),
                incumbent.to_td(),
                "{label}: incumbent"
            );
        }
        let end = session.into_tree();
        end.validate(&graph)
            .unwrap_or_else(|error| panic!("round {round} vertex end: {error}"));
        assert_eq!(
            end.to_td(),
            incumbent.to_td(),
            "round {round}: vertex into_tree"
        );

        let tree = start(&graph, &mut rng);
        let mut session =
            FlowCutterSession::new(&graph, tree.clone(), FlowCutterConfig::default()).unwrap();
        let mut incumbent = tree;
        for step in 0..200 {
            let label = format!("round {round} flowcutter step {step}");
            let budget = Budget::new(rng.below(40));
            let offer = rng.below(10) == 0;
            if offer {
                if let Some(proposal) = session.offer_current()
                    && let Some(accepted) = decide!(label, &graph, rng, proposal, incumbent)
                {
                    incumbent = accepted;
                }
            } else {
                match session.advance(budget) {
                    Advance::Proposal(proposal) => {
                        if let Some(accepted) = decide!(label, &graph, rng, proposal, incumbent) {
                            incumbent = accepted;
                        }
                    }
                    Advance::Paused(_) => {}
                    Advance::Exhausted => break,
                    _ => {}
                }
            }
            session
                .current()
                .validate(&graph)
                .unwrap_or_else(|error| panic!("{label}: invalid current: {error}"));
            assert_eq!(
                session.current().to_td(),
                incumbent.to_td(),
                "{label}: incumbent"
            );
        }
        let end = session.into_tree();
        end.validate(&graph)
            .unwrap_or_else(|error| panic!("round {round} flowcutter end: {error}"));
        assert_eq!(
            end.to_td(),
            incumbent.to_td(),
            "round {round}: into_tree is not the accepted tree"
        );
    }
}
