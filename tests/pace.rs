//! PACE text: what a `.gr` and a `.td` parse to, and what a rejection names.

use std::io::{self, Write};

use goatd::{Graph, TreeDecomposition};

#[derive(Default)]
struct WriteCounter {
    bytes: Vec<u8>,
    calls: usize,
}

impl Write for WriteCounter {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.calls += 1;
        self.bytes.extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_gr_file_parses_to_a_canonical_graph_and_writes_back_the_same() {
    // Comment lines, an edge given both ways, a self-loop and a duplicate.
    let text = "c a comment\np tw 4 5\n1 2\n2 1\n3 3\n2 3\n2 3\n";
    let graph = Graph::from_gr(text).expect("a well-formed .gr");
    assert_eq!(graph.num_vertices(), 4);
    assert_eq!(graph.edges(), [(0, 1), (1, 2)]);
    assert_eq!(graph.to_gr(), "p tw 4 2\n1 2\n2 3\n");
    assert_eq!(
        Graph::from_gr(&graph.to_gr()).expect("what to_gr wrote parses"),
        graph
    );
}

#[test]
fn a_gr_file_handles_already_sorted_self_loop_and_duplicate_edge_lines() {
    // Already strictly ascending edge lines (e.g. to_gr output).
    let sorted = Graph::from_gr("p tw 5 4\n1 2\n1 5\n2 3\n4 5\n").expect("sorted .gr");
    assert_eq!(sorted.edges(), [(0, 1), (0, 4), (1, 2), (3, 4)]);

    // Reversed endpoints that are strictly ascending once oriented.
    let reversed = Graph::from_gr("p tw 5 4\n2 1\n5 1\n3 2\n5 4\n").expect("reversed sorted .gr");
    assert_eq!(reversed.edges(), sorted.edges());

    // Self-loops count toward the declared edge-line count while being dropped.
    let with_loops =
        Graph::from_gr("p tw 5 5\n1 1\n1 2\n3 3\n2 3\n5 5\n").expect("sorted with self-loops");
    assert_eq!(with_loops.edges(), [(0, 1), (1, 2)]);

    let loops_only = Graph::from_gr("p tw 3 2\n1 1\n3 3\n").expect("self-loops only");
    assert_eq!(loops_only.num_vertices(), 3);
    assert!(loops_only.edges().is_empty());

    // Adjacent and non-adjacent duplicates in both orientations.
    let dups = Graph::from_gr("p tw 4 5\n1 2\n1 2\n3 4\n2 1\n4 3\n").expect("duplicates");
    assert_eq!(dups.edges(), [(0, 1), (2, 3)]);

    // Self-loops still validate vertex bounds and edge-line count.
    assert_rejection_mentions(
        Graph::from_gr("p tw 3 1\n4 4\n"),
        "an out-of-range self-loop",
        &["vertex 4", "declares 3"],
    );
    assert_rejection_mentions(
        Graph::from_gr("p tw 3 1\n1 1\n1 2\n"),
        "a self-loop pushing edge lines over the declared count",
        &["declares 1 edge lines", "contains 2"],
    );
}

#[test]
fn a_rejected_gr_names_what_is_wrong() {
    let cases: &[(&str, &str, &[&str])] = &[
        (
            "1 2\n",
            "an edge before the problem line",
            &["problem line"],
        ),
        ("p tw 2\n", "a truncated problem line", &["problem line"]),
        ("p tw 2 1\n0 1\n", "vertex 0", &["vertex 0", "1-based"]),
        (
            "p tw 2 1\n1 3\n",
            "a vertex past the count",
            &["vertex 3", "declares 2"],
        ),
        ("p tw 2 1\n1\n", "an edge with one endpoint", &["edge line"]),
        ("p tw x 1\n1 2\n", "a non-numeric vertex count", &[]),
        ("p tw 2 x\n1 2\n", "a non-numeric edge count", &[]),
        (
            "p tw 2 1 extra\n1 2\n",
            "extra fields on a problem line",
            &["problem line"],
        ),
        (
            "p tw 2 1\np tw 2 1\n1 2\n",
            "a second problem line",
            &["more than one problem line"],
        ),
        (
            "p tw 2 0\n1 2\n",
            "more edge lines than the problem line declares",
            &["declares 0 edge lines", "contains 1"],
        ),
        (
            "p tw 2 2\n1 2\n",
            "fewer edge lines than the problem line declares",
            &["declares 2 edge lines", "contains 1"],
        ),
        // A count too wide for a 32-bit pointer has to be rejected by the
        // check that knows what is wrong with it, not by the parser, or the
        // message depends on the target.
        (
            "p tw 2 18446744073709551615\n1 2\n",
            "an edge count wider than a 32-bit pointer",
            &["declares 18446744073709551615 edge lines", "contains 1"],
        ),
    ];
    for &(text, what, expected) in cases {
        assert_rejection_mentions(Graph::from_gr(text), what, expected);
    }
}

#[test]
fn a_td_file_parses_its_bags_and_tree_edges() {
    // Hand-crafted .td: 2 bags, 1 tree edge
    // Bag 1: vertices 1,2 → stored as 0,1
    // Bag 2: vertices 2,3 → stored as 1,2
    // The undirected tree edge is deliberately written in descending order.
    let td_str = "s td 2 2 3\nb 1 2 1\nb 2 3 2\n2 1\n";
    let td = TreeDecomposition::from_td(td_str).expect("Should parse");
    assert_eq!(td.bags().len(), 2);

    assert_eq!(td.bags()[0].vertices(), [0, 1]);
    assert_eq!(td.bags()[1].vertices(), [1, 2]);

    assert!(
        td.adjacency()[0].contains(&1),
        "Bag 0 should be adjacent to bag 1"
    );
    assert!(
        td.adjacency()[1].contains(&0),
        "Bag 1 should be adjacent to bag 0"
    );
}

#[test]
fn a_td_can_be_written_directly_to_an_io_writer() {
    let expected = "s td 2 2 3\nb 1 1 2\nb 2 2 3\n1 2\n";
    let td = TreeDecomposition::from_td(expected).expect("a well-formed .td");
    let mut written = Vec::new();

    td.write_td(&mut written).expect("write the decomposition");

    assert_eq!(written, expected.as_bytes());
}

#[test]
fn td_output_is_batched_by_line() {
    let expected = "s td 2 2 3\nb 1 1 2\nb 2 2 3\n1 2\n";
    let td = TreeDecomposition::from_td(expected).expect("a well-formed .td");
    let mut written = WriteCounter::default();

    td.write_td(&mut written).expect("write the decomposition");

    assert_eq!(written.bytes, expected.as_bytes());
    assert!(
        written.calls <= expected.lines().count(),
        "{} writes for {} lines",
        written.calls,
        expected.lines().count(),
    );
}

#[test]
fn td_comments_are_ignored() {
    let td_str = "c comment line\ns td 1 2 2\nb 1 1 2\n";
    let td = TreeDecomposition::from_td(td_str).expect("Should parse with comments");
    assert_eq!(td.bags().len(), 1);
    assert_eq!(td.bags()[0].vertices(), [0, 1]);
}

#[test]
fn empty_text_is_not_a_tree_decomposition() {
    let result = TreeDecomposition::from_td("");
    assert!(result.is_err(), "empty TD should error");
}

#[test]
fn a_solution_line_without_bags_is_not_a_tree_decomposition() {
    let result = TreeDecomposition::from_td("s td 2 2 3\n");
    assert!(result.is_err(), "TD with header but no bags should error");
}

#[test]
fn blank_lines_are_not_a_tree_decomposition() {
    let result = TreeDecomposition::from_td("\n\n\n");
    assert!(result.is_err(), "blank lines should give no bags");
}

/// Malformed output is rejected, never a panic, and the rejection names the id
/// it read and the count that id had to fit inside, which is the pair a reader
/// of the file needs to find the line at fault. Bag and vertex ids are written
/// 1-based, so `0` is not an id and the solution line's counts bound the rest.
///
/// The two cases whose expectation is empty are rejected by the number parser,
/// whose wording belongs to it.
#[test]
fn a_rejected_td_names_the_offending_id_and_the_count_it_was_checked_against() {
    let cases: &[(&str, &str, &[&str])] = &[
        (
            "s td 2 2 3\nb 0 1 2\nb 2 2 3\n",
            "bag id 0",
            &["bag id 0", "1-based"],
        ),
        (
            "s td 1 2 2\nb 1 0 2\n",
            "vertex 0",
            &["vertex 0", "1-based"],
        ),
        (
            "s td 2 2 3\nb 1 1 2\nb 2 2 3\n0 2\n",
            "bag id 0 on a tree edge",
            &["bag id 0", "1-based"],
        ),
        (
            "s td 1 2 2\nb 5 1 2\n",
            "a bag id past the declared bag count",
            &["bag id 5", "declares 1"],
        ),
        (
            "s td 1 2 2\nb 1 1 9\n",
            "a vertex past the declared vertex count",
            &["vertex 9", "declares 2"],
        ),
        (
            "s td 2 2 3\nb 1 1 2\nb 2 2 3\n1 9\n",
            "a tree edge past the declared bag count",
            &["bag id 9", "declares 2"],
        ),
        (
            "s td 1 1 1\nb 1 1\n1 1\n",
            "a self-loop in the bag tree",
            &["adjacent to itself", "1 1"],
        ),
        (
            "b 1 1 2\n",
            "a bag line before the solution line",
            &["before the solution line"],
        ),
        ("s td x 2 3\nb 1 1 2\n", "a non-numeric bag count", &[]),
        (
            "s td 1\nb 1 1 2\n",
            "a truncated solution line",
            &["malformed solution line"],
        ),
        ("s td 1 2 2\nb 1 1 x\n", "a non-numeric vertex", &[]),
        (
            "s not-td 1 2 2\nb 1 1 2\n",
            "the wrong solution kind",
            &["malformed solution line"],
        ),
        (
            "s td 1 x 2\nb 1 1 2\n",
            "a non-numeric maximum bag size",
            &[],
        ),
        (
            "s td 1 1 2\nb 1 1 2\n",
            "a bag larger than the declared maximum",
            &["maximum bag size 1", "contains 2 vertices"],
        ),
        (
            "s td 1 2 1\nb 1 1 1\n",
            "a repeated vertex within one bag",
            &["bag 1", "vertex 1", "more than once"],
        ),
        (
            "s td 1 3 2\nb 1 1 2\n",
            "a declared maximum larger than every bag",
            &["maximum bag size 3", "contains 2 vertices"],
        ),
        (
            "s td 1 1 1\ns td 1 1 1\nb 1 1\n",
            "a second solution line",
            &["more than one solution line"],
        ),
        (
            "s td 1 1 1\nb 1 1\nnot a tree edge\n",
            "a malformed tree edge",
            &["malformed tree edge"],
        ),
        (
            "s td 1 1 1\nb 1 1\none two\n",
            "a non-numeric tree edge",
            &[],
        ),
        (
            "s td 2 1 2\nb 1 1\nb 2 2\n",
            "a disconnected bag graph",
            &["bag tree has 0 edges", "tree on 2 bags has 1"],
        ),
        (
            "s td 3 1 3\nb 1 1\nb 2 2\nb 3 3\n1 2\n1 3\n2 3\n",
            "a cycle in the bag graph",
            &["bag tree has 3 edges", "tree on 3 bags has 2"],
        ),
        (
            "s td 2 1 3\nb 1 1\nb 2 2\n1 2\n",
            "a declared vertex absent from every bag",
            &["vertex 2", "no bag"],
        ),
        (
            "s td 3 2 3\nb 1 1 2\nb 2 2 3\nb 3 1 3\n1 2\n2 3\n",
            "a vertex whose bags are disconnected",
            &["vertex 0", "not connected"],
        ),
        (
            "s td 18446744073709551615 1 1\nb 1 1\n",
            "a bag count wider than the input",
            &["declares 18446744073709551615 bags", "bytes of input"],
        ),
        (
            "s td 1 1 4294967295\nb 1 1\n",
            "a vertex count wider than the input",
            &["declares 4294967295 vertices", "bytes of input"],
        ),
        // A bag needs a line of its own, four bytes at least, and a vertex has
        // to be listed inside one, which is two.
        (
            "s td 6 1 1\nb 1 1\n",
            "a bag count above what the file's bytes can hold bag lines for",
            &["declares 6 bags", "bytes of input"],
        ),
        (
            "s td 1 1 10\nb 1 1\n",
            "a vertex count above what the file's bytes can list",
            &["declares 10 vertices", "bytes of input"],
        ),
        (
            "s td 1 18446744073709551615 1\nb 1 1\n",
            "a maximum bag size wider than a 32-bit pointer",
            &[
                "declares maximum bag size 18446744073709551615",
                "largest bag contains 1",
            ],
        ),
        (
            "s td 1 1 1\nb 18446744073709551615 1\n",
            "a bag id wider than a 32-bit pointer",
            &["bag id 18446744073709551615 is out of range", "declares 1"],
        ),
        (
            "s td 3 1 3\nb 2 1\nb 3 2\nb 3 3\n1 2\n2 3\n",
            "a repeated bag id after a missing earlier bag id",
            &["bag 3", "more than once", "3 declared bags"],
        ),
        (
            "s td 3 1 3\nb 1 1\nb 1 2\nb 2 3\n1 2\n2 3\n",
            "a repeated first bag id",
            &["bag 1", "more than once", "3 declared bags"],
        ),
        (
            "s td 3 1 3\nb 1 1\nb 2 2\n1 2\n",
            "fewer bags than the solution line declares",
            &["declares 3 bags", "defines 2"],
        ),
    ];
    for &(td_str, what, expected) in cases {
        assert_rejection_mentions(TreeDecomposition::from_td(td_str), what, expected);
    }
}

fn assert_rejection_mentions<T>(result: Result<T, goatd::Error>, what: &str, expected: &[&str]) {
    let err = result.map(|_| ()).expect_err(what).to_string();
    for want in expected {
        assert!(
            err.contains(want),
            "{what}: the message must name {want:?}, got: {err}",
        );
    }
}

#[test]
fn a_disconnected_bag_graph_with_n_minus_one_edges_fails_connectivity() {
    // 4 bags, 3 tree edges forming a triangle on bags 1-2-3 plus isolated bag 4:
    // passes edge-count check (3 == 4 - 1) and reaches check_bag_tree_connectivity.
    let td_str = "s td 4 1 4\nb 1 1\nb 2 2\nb 3 3\nb 4 4\n1 2\n2 3\n1 3\n";
    assert_rejection_mentions(
        TreeDecomposition::from_td(td_str),
        "disconnected 4-bag/3-edge triangle plus isolate",
        &["bag 4", "not connected"],
    );
}

#[test]
fn out_of_order_bags_in_td_parse_into_indexed_bag_order() {
    let td_str = "s td 3 2 4\nb 3 3 4\nb 1 1 2\nb 2 2 3\n1 2\n2 3\n";
    let td = TreeDecomposition::from_td(td_str).expect("out-of-order bags parse");
    assert_eq!(td.bags().len(), 3);
    assert_eq!(td.bags()[0].vertices(), [0, 1]);
    assert_eq!(td.bags()[1].vertices(), [1, 2]);
    assert_eq!(td.bags()[2].vertices(), [2, 3]);
    let path = Graph::new(4, [(0, 1), (1, 2), (2, 3)]);
    td.validate(&path).expect("valid path decomposition");
}

#[test]
fn write_td_handles_empty_decomposition_and_disconnected_forest() {
    // Empty graph and 0-bag decomposition serializes as one empty bag.
    let empty_graph = Graph::new(0, []);
    let empty_td = TreeDecomposition::new(&empty_graph, Vec::<Vec<u32>>::new(), [])
        .expect("empty decomposition of empty graph is valid");
    assert!(empty_td.bags().is_empty());
    let rendered_empty = empty_td.to_td();
    assert_eq!(rendered_empty, "s td 1 0 0\nb 1\n");
    let parsed_empty = TreeDecomposition::from_td(&rendered_empty).expect("empty .td parses");
    parsed_empty
        .validate(&empty_graph)
        .expect("parsed empty .td validates");

    // Disconnected 2-component forest connects its roots in PACE .td output.
    let forest_graph = Graph::new(4, [(0, 1), (2, 3)]);
    let forest_td = TreeDecomposition::new(&forest_graph, [vec![0, 1], vec![2, 3]], [])
        .expect("disconnected bag forest is valid");
    let rendered_forest = forest_td.to_td();
    assert_eq!(rendered_forest, "s td 2 2 4\nb 1 1 2\nb 2 3 4\n1 2\n");
    let parsed_forest = TreeDecomposition::from_td(&rendered_forest).expect("forest .td parses");
    parsed_forest
        .validate(&forest_graph)
        .expect("parsed forest .td validates");
}

#[test]
fn from_gr_handles_empty_comment_only_wrong_format_three_token_and_zero_vertex_inputs() {
    let cases: &[(&str, &str, &[&str])] = &[
        ("", "empty input", &["no problem line"]),
        (
            "c comment only\n\n",
            "comment-only input",
            &["no problem line"],
        ),
        (
            "p cnf 2 1\n1 2\n",
            "wrong problem format",
            &["malformed problem line"],
        ),
        (
            "p tw 3 1\n1 2 3\n",
            "three-token edge line",
            &["malformed edge line"],
        ),
    ];
    for &(text, what, expected) in cases {
        assert_rejection_mentions(Graph::from_gr(text), what, expected);
    }

    let empty = Graph::from_gr("p tw 0 0\n").expect("zero-vertex graph parses");
    assert_eq!(empty.num_vertices(), 0);
    assert!(empty.edges().is_empty());
    assert_eq!(empty.to_gr(), "p tw 0 0\n");
}
