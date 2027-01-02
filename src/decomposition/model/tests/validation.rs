//! The tree-decomposition representation and the reader that fills it.

use crate::tests::td_fixture::{make_td, make_td_for};
use crate::{Graph, TreeDecomposition};

/// The bag list and the adjacency are indexed alike, and a consumer holding a
/// bag's position reads its neighbours at that same position. The solution line
/// sizes one and the bag lines fill the other, so a file whose two disagree
/// would slide a bag's neighbours onto a different bag.
#[test]
fn a_declared_bag_count_the_file_does_not_match_leaves_bags_and_adj_co_indexed() {
    // Three bags declared, two written.
    let short = "s td 3 2 3\nb 1 1 2\nb 2 2 3\n1 2\n";
    let err = TreeDecomposition::from_td(short)
        .map(|_| ())
        .expect_err("a file defining fewer bags than it declares is not a decomposition")
        .to_string();
    assert!(
        err.contains('3') && err.contains('2'),
        "the message must name both counts, got: {err}",
    );

    // The same disagreement reached the other way: as many bag lines as
    // declared, but one bag defined twice and another not at all.
    let repeated = "s td 3 2 3\nb 1 1 2\nb 1 2 3\nb 3 3\n";
    let err = TreeDecomposition::from_td(repeated)
        .map(|_| ())
        .expect_err("a bag defined twice leaves another undefined")
        .to_string();
    assert!(
        err.contains('1'),
        "the message must name the repeated bag, got: {err}",
    );

    // The well-formed file: one line per declared bag, and the two lists agree.
    let whole = TreeDecomposition::from_td("s td 3 2 3\nb 1 1 2\nb 2 2 3\nb 3 3\n1 2\n2 3\n")
        .expect("a file defining each declared bag once");
    assert_eq!(whole.bags.len(), whole.adj.len());
    assert!(whole.adj[1].contains(&0) && whole.adj[1].contains(&2));
}

/// The treewidth is one less than the largest bag, and a decomposition with
/// nothing in it is width zero rather than an underflow: no bags, one empty bag
/// and one single-vertex bag all decompose something that needs no separator at
/// all.
#[test]
fn treewidth_is_the_largest_bag_less_one_and_zero_when_there_is_nothing_to_decompose() {
    let cases = [
        (Vec::new(), 0, "no bags at all"),
        (vec![Vec::new()], 0, "one bag with nothing in it"),
        (vec![vec![0]], 0, "one bag holding one vertex"),
        (
            vec![vec![0, 1], vec![1, 2], vec![2, 3]],
            1,
            "a path of two-vertex bags",
        ),
        (vec![vec![0, 1], vec![1, 2, 3]], 2, "a widest bag of three"),
    ];
    for (bags, expected, what) in cases {
        let decomposition = make_td(bags, Vec::new());
        assert_eq!(
            decomposition.treewidth(),
            expected,
            "{what} has width {expected}",
        );
    }
}

#[test]
fn total_bag_size_is_the_sum_of_all_bag_cardinalities() {
    let td = make_td(vec![vec![0, 1], vec![1, 2, 3], vec![], vec![4]], Vec::new());

    assert_eq!(td.total_bag_size(), 6);
}

/// What `to_td` writes, `from_td` reads back as the same decomposition, and
/// the solution line carries the largest bag and the vertex count it was
/// given.
#[test]
fn a_decomposition_written_as_td_reads_back_as_itself() {
    let td = make_td(
        vec![vec![0, 1, 2], vec![1, 2, 3], vec![3, 4, 5]],
        vec![(0, 1), (1, 2)],
    );
    let text = td.to_td();
    assert!(
        text.starts_with("s td 3 3 6\n"),
        "the solution line names the bag count, the largest bag and the vertex count: {text}",
    );
    let back = TreeDecomposition::from_td(&text).expect("what to_td wrote parses");
    assert_eq!(back, td);
}

#[test]
fn pace_serialization_connects_a_decomposition_forest() {
    let forest = make_td(vec![vec![0], vec![1], vec![2]], Vec::new());

    let parsed = TreeDecomposition::from_td(&forest.to_td())
        .expect("PACE serialization connects the three bag components");
    assert_eq!(parsed.adj, vec![vec![1], vec![0, 2], vec![1]]);
    parsed
        .validate(&Graph::new(3, []))
        .expect("connecting components preserves the decomposition");
}

#[test]
fn an_empty_decomposition_is_written_as_one_empty_pace_bag() {
    let empty = TreeDecomposition::from_parts(0, Vec::new(), Vec::new());

    let text = empty.to_td();
    assert_eq!(text, "s td 1 0 0\nb 1\n");
    let parsed = TreeDecomposition::from_td(&text).expect("one empty bag is a PACE tree");
    parsed
        .validate(&Graph::new(0, []))
        .expect("the empty graph needs no vertices in its bag");
}

#[test]
fn validation_accepts_a_decomposition_of_the_graph() {
    let graph = Graph::new(4, [(0, 1), (1, 2), (2, 3)]);
    let td = make_td(
        vec![vec![0, 1], vec![1, 2], vec![2, 3]],
        vec![(0, 1), (1, 2)],
    );

    td.validate(&graph).expect("a path decomposition");
}

#[test]
fn validation_accepts_one_bag_tree_per_graph_component() {
    let td = make_td(vec![vec![0, 1], vec![2, 3], vec![4]], Vec::new());

    td.validate(&Graph::new(5, [(0, 1), (2, 3)]))
        .expect("a decomposition forest of a disconnected graph");
}

#[test]
fn an_empty_decomposition_validates_for_an_empty_graph() {
    let td = TreeDecomposition::from_parts(0, Vec::new(), Vec::new());

    td.validate(&Graph::new(0, [])).expect("the empty graph");
}

#[test]
fn an_empty_decomposition_does_not_validate_for_a_nonempty_graph() {
    let td = TreeDecomposition::from_parts(1, Vec::new(), Vec::new());

    let error = td
        .validate(&Graph::new(1, []))
        .expect_err("vertex 0 has no bag")
        .to_string();
    assert!(error.contains("vertex 0") && error.contains("no bag"));
}

#[test]
fn validation_requires_one_adjacency_list_per_bag() {
    let td = TreeDecomposition::from_parts(
        2,
        make_td(vec![vec![0], vec![1]], Vec::new()).bags,
        vec![Vec::new()],
    );

    let error = td
        .validate(&Graph::new(2, []))
        .expect_err("two bags need two adjacency lists")
        .to_string();
    assert!(error.contains("2 bags") && error.contains("1 adjacency"));
}

#[test]
fn validation_requires_bag_vertices_to_be_in_the_graph() {
    let td = make_td_for(3, vec![vec![0, 3]], Vec::new());

    let error = td
        .validate(&Graph::new(3, []))
        .expect_err("vertex 3 is outside 0..3")
        .to_string();
    assert!(error.contains("vertex 3") && error.contains("0..3"));
}

#[test]
fn validation_requires_each_vertex_to_occur_once_per_bag() {
    let td = make_td(vec![vec![0, 0]], Vec::new());

    let error = td
        .validate(&Graph::new(1, []))
        .expect_err("a bag is a set")
        .to_string();
    assert!(
        error.contains("bag 0") && error.contains("vertex 0") && error.contains("more than once")
    );
}

#[test]
fn validation_requires_bag_neighbours_to_exist() {
    let td =
        TreeDecomposition::from_parts(1, make_td(vec![vec![0]], Vec::new()).bags, vec![vec![1]]);

    let error = td
        .validate(&Graph::new(1, []))
        .expect_err("bag 1 does not exist")
        .to_string();
    assert!(error.contains("bag 0") && error.contains("neighbour 1") && error.contains("1 bags"));
}

#[test]
fn validation_rejects_a_bag_adjacent_to_itself() {
    let td =
        TreeDecomposition::from_parts(1, make_td(vec![vec![0]], Vec::new()).bags, vec![vec![0]]);

    let error = td
        .validate(&Graph::new(1, []))
        .expect_err("a loop is not a bag-tree edge")
        .to_string();
    assert!(error.contains("bag 0") && error.contains("itself"));
}

#[test]
fn validation_rejects_a_duplicate_bag_neighbour() {
    let td = TreeDecomposition::from_parts(
        1,
        make_td(vec![vec![0], vec![0]], Vec::new()).bags,
        vec![vec![1, 1], vec![0]],
    );

    let error = td
        .validate(&Graph::new(1, []))
        .expect_err("one bag edge cannot be listed twice")
        .to_string();
    assert!(
        error.contains("bag 1") && error.contains("more than once") && error.contains("list 0")
    );
}

#[test]
fn validation_requires_bag_adjacency_to_be_symmetric() {
    let td = TreeDecomposition::from_parts(
        1,
        make_td(vec![vec![0], vec![0]], Vec::new()).bags,
        vec![vec![1], Vec::new()],
    );

    let error = td
        .validate(&Graph::new(1, []))
        .expect_err("an undirected bag edge needs both directions")
        .to_string();
    assert!(error.contains("bag 0") && error.contains("1") && error.contains("reverse"));
}

#[test]
fn validation_requires_the_bag_adjacency_to_be_acyclic() {
    let td = make_td(
        vec![vec![0], vec![0], vec![0]],
        vec![(0, 1), (1, 2), (2, 0)],
    );

    let error = td
        .validate(&Graph::new(1, []))
        .expect_err("a cycle is not a decomposition tree")
        .to_string();
    assert!(error.contains("3 edges") && error.contains("forest") && error.contains("2"));
}

#[test]
fn validation_requires_every_graph_vertex_to_be_in_a_bag() {
    let td = make_td_for(4, vec![vec![0, 1], vec![1, 2]], vec![(0, 1)]);

    let error = td
        .validate(&Graph::new(4, [(0, 1), (1, 2)]))
        .expect_err("vertex 3 is missing")
        .to_string();
    assert!(error.contains("vertex 3") && error.contains("no bag"));
}

#[test]
fn validation_requires_every_graph_edge_to_be_in_a_bag() {
    let td = make_td(vec![vec![0, 1], vec![1, 2]], vec![(0, 1)]);

    let error = td
        .validate(&Graph::new(3, [(0, 2)]))
        .expect_err("the endpoints never share a bag")
        .to_string();
    assert!(error.contains("edge (0, 2)") && error.contains("no bag"));
}

#[test]
fn validation_rejects_a_graph_edge_with_an_out_of_range_endpoint() {
    let td = make_td(vec![vec![0]], Vec::new());
    let graph = Graph {
        num_vertices: 1,
        edges: vec![(0, 2)],
    };

    let error = td
        .validate(&graph)
        .expect_err("vertex 2 is not in the graph")
        .to_string();
    assert!(error.contains("edge (0, 2)") && error.contains("outside 0..1"));
}

#[test]
fn validation_requires_the_running_intersection_property() {
    let td = make_td(
        vec![vec![0, 1], vec![1, 2], vec![0, 2]],
        vec![(0, 1), (1, 2)],
    );

    let error = td
        .validate(&Graph::new(3, [(0, 1), (1, 2), (0, 2)]))
        .expect_err("the two bags holding vertex 0 are separated")
        .to_string();
    assert!(error.contains("vertex 0") && error.contains("not connected"));
}

#[test]
fn covers_edges_checks_vertex_counts_coverage_and_forest_components() {
    let empty_td = TreeDecomposition::from_parts(0, Vec::new(), Vec::new());
    assert!(empty_td.covers_edges(&Graph::new(0, [])));
    assert!(!empty_td.covers_edges(&Graph::new(1, [])));
    assert!(
        !TreeDecomposition::from_parts(1, Vec::new(), Vec::new()).covers_edges(&Graph::new(1, []))
    );

    let path_td = make_td(
        vec![vec![0, 1], vec![1, 2], vec![2, 3], vec![2, 4]],
        vec![(0, 1), (1, 2), (2, 3)],
    );
    assert!(path_td.covers_edges(&Graph::new(5, [(0, 1), (1, 2), (2, 3), (2, 4)])));
    assert!(!path_td.covers_edges(&Graph::new(5, [(0, 1), (3, 4)])));
    assert!(!path_td.covers_edges(&Graph::new(5, [(0, 3)])));
    assert!(!path_td.covers_edges(&Graph::new(4, [(0, 1)])));

    let missing_vertex = make_td_for(3, vec![vec![0, 1]], Vec::new());
    assert!(!missing_vertex.covers_edges(&Graph::new(3, [(0, 1)])));

    let forest_td = make_td(vec![vec![0, 1], vec![2, 3]], Vec::new());
    assert!(forest_td.covers_edges(&Graph::new(4, [(0, 1), (2, 3)])));
    assert!(!forest_td.covers_edges(&Graph::new(4, [(0, 1), (0, 2), (2, 3)])));

    let out_of_range = Graph {
        num_vertices: 2,
        edges: vec![(0, 5)],
    };
    assert!(!make_td(vec![vec![0, 1]], Vec::new()).covers_edges(&out_of_range));
}
