use std::time::{Duration, Instant};

use goatd::decomposition::{
    self, FlowCutterConfig, FlowCutterSession,
    polishing::{Advance, Budget, Pause},
    vertex_rebuild,
};
use goatd::{Error, Graph, TreeDecomposition, meter};

mod common;
use common::{giant_bag as giant, grid, path};

#[test]
fn zero_and_expired_slices_do_no_lazy_work_even_with_a_work_clock() {
    let graph = grid(4);
    let tree = giant(&graph);
    let _clock = meter::arm(Instant::now());
    let mut vertex = vertex_rebuild::Session::new(&graph, tree.clone()).unwrap();
    let mut flow =
        FlowCutterSession::new(&graph, tree.clone(), FlowCutterConfig::default()).unwrap();
    assert!(matches!(
        vertex.advance(Budget::new(0)),
        Advance::Paused(Pause::Steps)
    ));
    assert!(matches!(
        flow.advance(Budget::new(0)),
        Advance::Paused(Pause::Steps)
    ));
    let expired = Budget::new(100).with_deadline(Instant::now());
    assert!(matches!(
        vertex.advance(expired),
        Advance::Paused(Pause::Deadline)
    ));
    assert!(matches!(
        flow.advance(expired),
        Advance::Paused(Pause::Deadline)
    ));
    assert_eq!(vertex.progress().steps, 0);
    assert_eq!(flow.progress().steps, 0);
    assert_eq!(vertex.current().to_td(), tree.to_td());
    assert_eq!(flow.current().to_td(), tree.to_td());
}

#[test]
fn rejected_vertex_proposals_resume_the_same_sweep() {
    let graph = grid(3);
    let run = |budget| {
        let tree = giant(&graph);
        let original = tree.to_td();
        let mut session = vertex_rebuild::Session::new(&graph, tree).unwrap();
        let mut proposals = Vec::new();
        let mut exhausted = false;
        for _ in 0..100 {
            match session.advance(Budget::new(budget)) {
                Advance::Proposal(proposal) => {
                    proposal.candidate().validate(&graph).unwrap();
                    proposals.push(proposal.candidate().to_td());
                }
                Advance::Paused(Pause::Steps) => {}
                Advance::Exhausted => {
                    exhausted = true;
                    break;
                }
                _ => panic!("unexpected pause"),
            }
        }
        assert!(exhausted, "a rejected sweep must terminate");
        assert_eq!(session.current().to_td(), original);
        assert_eq!(session.progress().attempted, graph.num_vertices() as u64);
        (proposals, session.progress().steps)
    };
    let continuous = run(100);
    assert!(!continuous.0.is_empty());
    assert_eq!(continuous, run(1));
}

#[test]
fn callers_can_accept_a_proposal_without_a_strict_width_improvement() {
    let graph = Graph::new(4, [(0, 1), (1, 2), (2, 3)]);
    let tree = TreeDecomposition::new(
        &graph,
        [vec![0, 1], vec![1, 2], vec![2, 3]],
        [(0, 1), (1, 2)],
    )
    .unwrap();
    let mut session = vertex_rebuild::Session::new(&graph, tree).unwrap();
    let Advance::Proposal(proposal) = session.advance(Budget::new(100)) else {
        panic!("a reconstruction should be offered");
    };
    assert_eq!(
        proposal.candidate().treewidth(),
        proposal.current().treewidth()
    );
    let accepted = proposal.candidate().to_td();
    proposal.accept();
    assert_eq!(session.current().to_td(), accepted);
    assert_eq!(session.progress().accepted, 1);
    let next =
        FlowCutterSession::new(&graph, session.into_tree(), FlowCutterConfig::default()).unwrap();
    assert_eq!(next.current().to_td(), accepted);
    assert_eq!(next.progress().attempted, 0);
}

#[test]
fn explicit_vertex_order_counts_attempts_without_candidates() {
    let graph = Graph::new(4, [(1, 2), (2, 3)]);
    let mut session = vertex_rebuild::Session::new(&graph, giant(&graph)).unwrap();
    assert!(session.set_vertex_order(vec![0, 1, 1, 3]).is_err());
    session.set_vertex_order(vec![0, 3, 2, 1]).unwrap();
    assert!(matches!(
        session.advance(Budget::new(1)),
        Advance::Paused(Pause::Steps)
    ));
    assert!(matches!(
        session.advance(Budget::new(1)),
        Advance::Paused(Pause::Steps)
    ));
    assert_eq!(session.progress().attempted, 1);
    assert_eq!(session.progress().proposed, 0);
    assert!(matches!(
        session.advance(Budget::new(1)),
        Advance::Proposal(_)
    ));
    assert_eq!(session.progress().attempted, 2);
}

#[test]
fn sliced_separator_search_preserves_recursive_proposals_and_acceptance() {
    let graph = grid(4);
    let config = FlowCutterConfig::default()
        .with_iterations(4)
        .with_vertex_limits(4, None)
        .with_max_depth(3);
    let run = |budget| {
        let mut session = FlowCutterSession::new(&graph, giant(&graph), config).unwrap();
        let mut proposals = Vec::new();
        let mut recursive = false;
        let mut exhausted = false;
        for _ in 0..10_000 {
            let subregion = session
                .region_vertices()
                .is_some_and(|vertices| vertices.len() < graph.num_vertices() as usize);
            match session.advance(Budget::new(budget)) {
                Advance::Proposal(proposal) => {
                    recursive |= subregion;
                    proposal.current().validate(&graph).unwrap();
                    proposal.candidate().validate(&graph).unwrap();
                    let key = |tree: &TreeDecomposition| (tree.treewidth(), tree.total_bag_size());
                    let accept = key(proposal.candidate()) < key(proposal.current());
                    proposals.push((proposal.candidate().to_td(), accept));
                    if accept {
                        proposal.accept();
                    }
                }
                Advance::Paused(Pause::Steps) => {}
                Advance::Exhausted => {
                    exhausted = true;
                    break;
                }
                _ => panic!("unexpected pause"),
            }
        }
        assert!(
            exhausted,
            "bounded recursion and restart counts must terminate"
        );
        assert!(
            recursive,
            "the fixture must exercise a recursive replacement"
        );
        let progress = session.progress();
        (
            proposals,
            session.into_tree().to_td(),
            progress.steps,
            progress.attempted,
        )
    };
    assert_eq!(run(10_000), run(1));
}

#[test]
fn inspecting_the_current_separator_does_not_restart_it() {
    let graph = grid(4);
    let mut session = FlowCutterSession::new(
        &graph,
        giant(&graph),
        FlowCutterConfig::default().with_iterations(4),
    )
    .unwrap();
    let original = session.current().to_td();
    let Advance::Proposal(proposal) = session.advance(Budget::new(10_000)) else {
        panic!("a restart should offer a separator");
    };
    proposal.reject();
    let attempts = session.progress().attempted;
    assert!(session.set_config(FlowCutterConfig::default()).is_err());
    let proposal = session
        .offer_current()
        .expect("a completed restart has a current separator");
    proposal.candidate().validate(&graph).unwrap();
    proposal.reject();
    assert_eq!(session.progress().attempted, attempts);
    assert_eq!(session.current().to_td(), original);
}

#[test]
fn recursive_acceptance_commits_the_complete_offered_tree() {
    let graph = grid(5);
    for accept_every in [1, 2] {
        let config = FlowCutterConfig::default()
            .with_iterations(3)
            .with_vertex_limits(3, None)
            .with_max_depth(4);
        let mut session = FlowCutterSession::new(&graph, giant(&graph), config).unwrap();
        let mut proposals = 0;
        let mut exhausted = false;
        for _ in 0..20_000 {
            let mut accepted = None;
            match session.advance(Budget::new(1)) {
                Advance::Proposal(proposal) => {
                    proposal.candidate().validate(&graph).unwrap();
                    proposals += 1;
                    if proposals % accept_every == 0 {
                        accepted = Some(proposal.candidate().to_td());
                        proposal.accept();
                    }
                }
                Advance::Paused(Pause::Steps) => {}
                Advance::Exhausted => {
                    exhausted = true;
                    break;
                }
                _ => panic!("unexpected pause"),
            }
            if let Some(tree) = accepted {
                assert_eq!(session.current().to_td(), tree);
            }
            session.current().validate(&graph).unwrap();
        }
        assert!(exhausted);
        assert!(proposals > 2);
    }
}

#[test]
fn callers_can_accept_a_wider_separator_proposal() {
    let graph = grid(5);
    let tree =
        goatd::elimination::decompose(&graph, goatd::elimination::Order::MinFill, 0, None).unwrap();
    let mut session =
        FlowCutterSession::new(&graph, tree, FlowCutterConfig::default().with_iterations(8))
            .unwrap();
    let mut accepted = None;
    while let Advance::Proposal(proposal) = session.advance(Budget::new(10_000)) {
        if proposal.candidate().treewidth() > proposal.current().treewidth() {
            proposal.candidate().validate(&graph).unwrap();
            accepted = Some(proposal.candidate().to_td());
            proposal.accept();
            break;
        }
    }
    assert_eq!(
        session.current().to_td(),
        accepted.expect("fixture must offer a wider valid tree")
    );
}

#[test]
fn reinsertion_real_deadline_ignores_advanced_work_clock() {
    let graph = Graph::new(3, [(0, 1), (1, 2)]);
    let tree = TreeDecomposition::new(&graph, [vec![0, 1, 2]], []).unwrap();
    let mut session = vertex_rebuild::Session::new(&graph, tree).unwrap();
    let _clock = meter::arm(Instant::now());
    meter::charge(meter::UNITS_PER_MS * 120_000);
    let budget = Budget::new(1).with_deadline(Instant::now() + Duration::from_secs(60));
    let result = session.advance(budget);
    assert!(
        matches!(result, Advance::Paused(Pause::Steps)),
        "future real deadline must permit setup"
    );
    drop(result);
    assert_eq!(session.progress().steps, 1);
}

#[test]
fn the_checked_entry_rejects_a_tree_for_a_different_graph() {
    let graph = Graph::new(2, []);
    let tree = TreeDecomposition::new(&graph, [vec![0], vec![1]], [(0, 1)]).unwrap();
    assert!(vertex_rebuild::improve(&Graph::new(2, [(0, 1)]), &tree, Instant::now()).is_err());
}

#[test]
fn separator_search_obeys_the_refinement_work_deadline() {
    let graph = path(128);
    let tree = giant(&graph);
    let _clock = meter::arm(Instant::now());
    let before = meter::units_spent();

    let result =
        decomposition::refine_with_flowcutter(tree, &graph, Some(Duration::from_millis(1)))
            .unwrap();

    result.validate(&graph).unwrap();
    let spent = meter::units_spent() - before;
    assert!(spent > 0, "the separator search must start");
    assert!(
        spent <= 2 * meter::UNITS_PER_MS,
        "a one-millisecond allocation spent {spent} work units"
    );
}

#[test]
fn flowcutter_config_validation_checks_all_bounds() {
    let invalid = [
        FlowCutterConfig::default().with_search_steps(1, 0, 100),
        FlowCutterConfig::default().with_search_steps(1, 200, 100),
        FlowCutterConfig::default().with_search_steps(1, 1, i64::MAX as u64 + 1),
        FlowCutterConfig::default().with_iterations(0),
        FlowCutterConfig::default().with_iterations(i32::MAX as u32 + 1),
        FlowCutterConfig::default().with_vertex_limits(10, Some(9)),
    ];
    for config in invalid {
        assert!(
            matches!(config.validate(), Err(Error::InvalidInput(_))),
            "{config:?} must be rejected"
        );
    }

    assert!(FlowCutterConfig::default().validate().is_ok());
    assert!(
        FlowCutterConfig::default()
            .with_search_steps(0, 1, 1)
            .validate()
            .is_ok()
    );
    assert!(
        FlowCutterConfig::default()
            .with_search_steps(1, 1, i64::MAX as u64)
            .with_iterations(i32::MAX as u32)
            .with_vertex_limits(10, Some(10))
            .validate()
            .is_ok()
    );

    let graph = grid(4);
    assert!(matches!(
        FlowCutterSession::new(
            &graph,
            giant(&graph),
            FlowCutterConfig::default().with_iterations(0),
        ),
        Err(Error::InvalidInput(_))
    ));
}

#[test]
fn flowcutter_session_set_config_and_search_steps_govern_subsequent_searches() {
    let graph = grid(4);
    let mut session = FlowCutterSession::new(
        &graph,
        giant(&graph),
        FlowCutterConfig::default().with_max_depth(0),
    )
    .unwrap();

    // Invalid updates are rejected without corrupting the session.
    assert!(matches!(
        session.set_config(FlowCutterConfig::default().with_iterations(0)),
        Err(Error::InvalidInput(_))
    ));

    // Replacing the config before a search begins enables separator search.
    session
        .set_config(
            FlowCutterConfig::default()
                .with_search_steps(2, 100, 500)
                .with_iterations(2)
                .with_vertex_limits(4, Some(16))
                .with_max_depth(1),
        )
        .unwrap();
    let Advance::Proposal(proposal) = session.advance(Budget::new(10_000)) else {
        panic!("updated config should search the 4x4 grid");
    };
    proposal.candidate().validate(&graph).unwrap();
    proposal.accept();

    // Accepting clears the active search, so set_config succeeds again.
    session
        .set_config(FlowCutterConfig::default().with_max_depth(0))
        .unwrap();
    assert!(matches!(
        session.advance(Budget::new(10_000)),
        Advance::Exhausted
    ));
    session.current().validate(&graph).unwrap();

    // `with_search_steps` caps restart count before `with_iterations`.
    // On a 4x4 grid (n = 16, 2m = 48), each restart costs 1 step.
    for limit in [2u64, 5] {
        let mut bounded = FlowCutterSession::new(
            &graph,
            giant(&graph),
            FlowCutterConfig::default()
                .with_search_steps(1, limit, limit)
                .with_iterations(10)
                .with_vertex_limits(4, None)
                .with_max_depth(1),
        )
        .unwrap();
        while let Advance::Proposal(proposal) = bounded.advance(Budget::new(10_000)) {
            proposal.reject();
        }
        assert_eq!(bounded.progress().attempted, limit);
    }
}

#[test]
fn vertex_rebuild_session_pauses_with_setup_estimate_when_deadline_is_tight() {
    // 15,000-vertex single bag: bag_squares = 225,000,000 => 290 ms setup
    // estimate, which exceeds 1 s / 8 = 125 ms without risking Deadline expiry.
    let graph = Graph::new(15_000, []);
    let mut session = vertex_rebuild::Session::new(&graph, giant(&graph)).unwrap();
    let budget = Budget::new(1).with_deadline(Instant::now() + Duration::from_secs(1));
    assert!(matches!(
        session.advance(budget),
        Advance::Paused(Pause::SetupEstimate)
    ));
    assert_eq!(session.progress().steps, 0);
}
