use std::error::Error as _;
use std::time::Duration;

use goatd::decomposition::{
    decompose_by_merging, minimalize_triangulation, refine_with_flowcutter,
};
use goatd::elimination::{Order, decompose};
use goatd::embedding::{DEFAULT_MAX_ROUNDS, DEFAULT_PATIENCE, DEFAULT_TOLERANCE, Embedding};
use goatd::portfolio::{Hedge, HedgeSeries, PortfolioConfig, candidates};
use goatd::{Error, Graph, TreeDecomposition};

mod common;

#[test]
fn graph_and_decomposition_are_readable_without_exposing_storage() {
    let graph = Graph::new(4, [(1, 0), (2, 1), (0, 1), (2, 2)]);
    assert_eq!(graph.num_vertices(), 4);
    assert_eq!(graph.edges(), [(0, 1), (1, 2)]);

    let td = TreeDecomposition::new(&graph, [vec![1, 0], vec![2, 1], vec![3]], [(0, 1)])
        .expect("a decomposition forest of the graph");
    assert_eq!(td.num_vertices(), 4);
    assert_eq!(td.bags()[0].vertices(), [0, 1]);
    assert_eq!(td.adjacency()[0], [1]);
    assert!(td.to_td().starts_with("s td 3 2 4\n"));
}

#[test]
fn decomposition_constructor_checks_the_graph_contract() {
    let graph = Graph::new(3, [(0, 2)]);
    let error = TreeDecomposition::new(&graph, [vec![0, 1], vec![1, 2]], [(0, 1)])
        .expect_err("no bag covers edge (0, 2)")
        .to_string();
    assert!(error.contains("edge (0, 2)") && error.contains("no bag"));
}

#[test]
#[should_panic(expected = "endpoint outside 0..3")]
fn graph_constructor_rejects_out_of_range_endpoints() {
    let _ = Graph::new(3, [(0, 3)]);
}

#[test]
fn fallible_graph_construction_reports_out_of_range_endpoints() {
    let error = Graph::try_new(3, [(0, 3)]).unwrap_err();

    assert!(error.to_string().contains("edge (0, 3)"));
    assert!(error.to_string().contains("outside 0..3"));
}

#[test]
fn induced_subgraph_is_a_self_contained_public_operation() {
    let graph = Graph::new(5, [(0, 3), (3, 4), (1, 4)]);
    let induced = graph.induced_subgraph(&[4, 3, 0]).unwrap();

    assert_eq!(induced.edges(), [(0, 1), (1, 2)]);
}

#[test]
fn decomposition_projection_owns_its_mapping() {
    let graph = Graph::new(4, [(0, 1), (1, 2), (2, 3)]);
    let td = TreeDecomposition::new(
        &graph,
        [vec![0, 1], vec![1, 2], vec![2, 3]],
        [(0, 1), (1, 2)],
    )
    .unwrap();

    let projection = td.project(&[3, 2]).unwrap();
    assert_eq!(projection.local_to_original(), [2, 3]);
    assert_eq!(projection.decomposition().bags()[0].vertices(), [0]);
    assert_eq!(projection.decomposition().bags()[1].vertices(), [0, 1]);

    let (decomposition, local_to_original) = projection.into_parts();
    assert_eq!(decomposition.num_vertices(), 2);
    assert_eq!(local_to_original, [2, 3]);
}

#[test]
fn decomposition_rooting_rejects_an_unknown_bag() {
    let graph = Graph::new(1, []);
    let td = TreeDecomposition::new(&graph, [vec![0]], []).unwrap();

    assert!(td.rooted_forest([1]).is_err());
}

#[test]
fn decomposition_constructor_canonicalizes_bag_edge_order() {
    let graph = Graph::new(5, []);
    let bags = [vec![0], vec![0, 1], vec![0, 2], vec![0, 3], vec![0, 4]];
    let ascending =
        TreeDecomposition::new(&graph, bags.clone(), [(0, 1), (0, 2), (0, 3), (0, 4)]).unwrap();
    let descending =
        TreeDecomposition::new(&graph, bags, [(4, 0), (3, 0), (2, 0), (1, 0)]).unwrap();

    assert_eq!(ascending.adjacency(), descending.adjacency());
    assert_eq!(
        ascending.rooted_forest([0]).unwrap(),
        descending.rooted_forest([0]).unwrap(),
    );
}

#[test]
fn decomposition_rooting_visits_every_component() {
    let graph = Graph::new(3, []);
    let td = TreeDecomposition::new(&graph, [vec![0], vec![1], vec![2]], []).unwrap();
    let rooted = td.rooted_forest([2]).unwrap();

    assert_eq!(rooted.order(), [2, 0, 1]);
    assert_eq!(rooted.parents(), [None, None, None]);
    assert_eq!(rooted.depths(), [0, 0, 0]);
    assert_eq!(rooted.component_roots(), [2, 0, 1]);
}

#[test]
fn decomposition_refinement_rejects_a_decomposition_of_another_graph() {
    let one = Graph::new(1, []);
    let two = Graph::new(2, []);
    let td = TreeDecomposition::new(&one, [vec![0]], []).unwrap();

    assert!(goatd::decomposition::refine_with_flowcutter(td, &two, None).is_err());
}

#[test]
fn sampled_constructions_check_the_weight_count() {
    let graph = Graph::new(3, [(0, 1), (1, 2)]);
    let weights = [1, 1];

    assert!(decompose(&graph, Order::MinFillSampled { weights: &weights }, 0, None,).is_err());
    assert!(
        decompose(
            &graph,
            Order::FillDegreeSampled {
                weights: &weights,
                degree_coefficient: -16,
            },
            0,
            None,
        )
        .is_err()
    );
    assert!(candidates(&graph, &weights, 0, PortfolioConfig::standard()).is_err());
}

#[test]
fn elimination_rejects_an_unrepresentable_budget() {
    let graph = Graph::new(1, []);

    assert!(decompose(&graph, Order::MinFill, 0, Some(Duration::MAX)).is_err());
}

#[test]
fn a_placement_ranks_the_ends_of_a_path_first() {
    let graph = Graph::new(9, (0..8).map(|vertex| (vertex, vertex + 1)));

    let embedding = Embedding::compute(
        &graph,
        1,
        7,
        DEFAULT_MAX_ROUNDS,
        DEFAULT_PATIENCE,
        DEFAULT_TOLERANCE,
        &mut || false,
    );
    let weights = embedding.rank_weights(true);

    assert_eq!(embedding.num_vertices(), 9);
    assert_eq!(embedding.dim(), 1);
    assert_eq!(weights.len(), 9);
    let drawn_first = weights
        .iter()
        .enumerate()
        .min_by_key(|&(_, weight)| weight)
        .map(|(vertex, _)| vertex);
    assert!(
        drawn_first == Some(0) || drawn_first == Some(8),
        "an end of the path is the most peripheral vertex, got {drawn_first:?}"
    );
    assert_eq!(weights[4], *weights.iter().max().expect("nine weights"));
}

#[test]
fn a_portfolio_hedge_that_could_never_be_placed_is_rejected() {
    let graph = Graph::new(3, [(0, 1), (1, 2)]);
    let weights = [1; 3];
    let too_many_dimensions =
        PortfolioConfig::standard().with_hedge(Hedge::Passes(HedgeSeries::eccentricity_dims(&[9])));

    assert!(candidates(&graph, &weights, 0, too_many_dimensions).is_err());
    assert!(
        candidates(
            &graph,
            &weights,
            0,
            PortfolioConfig::standard().with_hedge(Hedge::Off)
        )
        .is_ok()
    );
}

#[test]
fn decomposition_passes_reject_unrepresentable_budgets() {
    let graph = common::path(4);
    let td = common::giant_bag(&graph);

    assert!(matches!(
        minimalize_triangulation(td.clone(), &graph, Some(Duration::MAX)),
        Err(Error::InvalidInput(_))
    ));
    assert!(matches!(
        refine_with_flowcutter(td, &graph, Some(Duration::MAX)),
        Err(Error::InvalidInput(_))
    ));
    assert!(matches!(
        decompose_by_merging(&graph, 0, Some(Duration::MAX)),
        Err(Error::InvalidInput(_))
    ));
}

#[test]
fn errors_with_context_display_that_context_verbatim() {
    for error in [
        Error::InvalidInput("bad parameter".into()),
        Error::Parse("bad graph".into()),
        Error::InvalidDecomposition("bad bags".into()),
        Error::TooLarge("too many vertices".into()),
    ] {
        let expected = match &error {
            Error::InvalidInput(message)
            | Error::Parse(message)
            | Error::InvalidDecomposition(message)
            | Error::TooLarge(message) => message,
            Error::NoDecomposition => unreachable!(),
            _ => unreachable!("the test constructs only errors with stored context"),
        };
        assert_eq!(error.to_string(), expected.as_str());
        assert!(error.source().is_none());
    }
}

#[test]
fn a_missing_flowcutter_result_has_a_stable_public_message() {
    let error = Error::NoDecomposition;

    assert_eq!(error.to_string(), "FlowCutter returned no decomposition");
    assert!(error.source().is_none());
}
