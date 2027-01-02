use crate::Graph;
use crate::graph::{LocalIds, NOT_IN_SET, canonical_edges, index_by_vertex};
use crate::tests::td_fixture;

/// Reference induced-edge restriction used to check [`Graph::induced_subgraph`]
/// output and meter parity.
fn induced_edges(edges: &[(u32, u32)], subset: &[u32], local: &mut LocalIds) -> Vec<(u32, u32)> {
    crate::meter::charge(edges.len() as u64);
    let out: Vec<(u32, u32)> = local.marking(subset, |position| {
        edges
            .iter()
            .filter_map(|&(u, v)| {
                let (lu, lv) = (position[u as usize], position[v as usize]);
                (lu != NOT_IN_SET && lv != NOT_IN_SET).then_some((lu, lv))
            })
            .collect()
    });
    canonical_edges(out)
}

#[test]
fn graph_new_canonicalizes_orientation_duplicates_order_and_self_loops() {
    let graph = Graph::new(5, [(3, 1), (1, 3), (4, 4), (0, 2), (3, 1)]);

    assert_eq!(graph.num_vertices(), 5);
    assert_eq!(graph.edges(), [(0, 2), (1, 3)]);
}

#[test]
fn a_subset_restriction_uses_subset_order_as_the_local_numbering() {
    let edges = [(2, 5), (5, 7), (2, 7), (1, 7), (7, 5)];
    let subset = [5, 2, 7];
    let mut local = LocalIds::new(8);

    assert_eq!(
        induced_edges(&edges, &subset, &mut local),
        vec![(0, 1), (0, 2), (1, 2)]
    );
    assert_eq!(index_by_vertex(&subset)[&5], 0);
    assert_eq!(index_by_vertex(&subset)[&2], 1);
    assert_eq!(index_by_vertex(&subset)[&7], 2);
}

#[test]
fn a_subset_restriction_drops_edges_with_an_endpoint_outside_the_subset() {
    let mut local = LocalIds::new(4);
    let restricted = induced_edges(&[(0, 1), (1, 2), (2, 3)], &[1, 2], &mut local);

    assert_eq!(restricted, vec![(0, 1)]);
}

#[test]
fn a_reused_scratch_index_restricts_the_same_way_every_time() {
    let edges = [(0, 1), (1, 2), (2, 3), (3, 4), (0, 4)];
    let mut local = LocalIds::new(5);

    // The scratch comes back unmarked, so a second subset that overlaps the
    // first sees only its own vertices.
    let first = induced_edges(&edges, &[1, 2, 3], &mut local);
    let second = induced_edges(&edges, &[4, 0], &mut local);
    let third = induced_edges(&edges, &[1, 2, 3], &mut local);

    assert_eq!(first, vec![(0, 1), (1, 2)]);
    assert_eq!(second, vec![(0, 1)]);
    assert_eq!(third, first);
}

#[test]
fn an_induced_subgraph_uses_the_requested_vertex_order() {
    let graph = Graph::new(8, [(2, 5), (5, 7), (2, 7), (1, 7)]);
    let induced = graph.induced_subgraph(&[5, 2, 7]).unwrap();

    assert_eq!(induced.num_vertices(), 3);
    assert_eq!(induced.edges(), [(0, 1), (0, 2), (1, 2)]);
}

#[test]
fn an_induced_subgraph_rejects_an_ambiguous_vertex_list() {
    let graph = Graph::new(4, []);

    assert!(graph.induced_subgraph(&[0, 0]).is_err());
    assert!(graph.induced_subgraph(&[4]).is_err());
}

#[test]
fn graph_try_new_handles_sorted_reversed_duplicates_self_loops_and_oob() {
    // Already strictly ascending.
    let sorted = Graph::try_new(5, [(0, 1), (0, 3), (1, 2), (3, 4)]).unwrap();
    assert_eq!(sorted.edges(), [(0, 1), (0, 3), (1, 2), (3, 4)]);

    // Reversed endpoints that become strictly ascending once oriented.
    let reversed = Graph::try_new(5, [(1, 0), (3, 0), (2, 1), (4, 3)]).unwrap();
    assert_eq!(reversed.edges(), sorted.edges());

    // Self-loops interleaved with strictly ascending edges.
    let with_loops = Graph::try_new(5, [(0, 0), (0, 1), (2, 2), (0, 3), (4, 4)]).unwrap();
    assert_eq!(with_loops.edges(), [(0, 1), (0, 3)]);

    // Adjacent duplicates (same and reversed orientation) still deduplicate.
    let with_dups = Graph::try_new(5, [(0, 1), (0, 1), (1, 0), (1, 2), (1, 2)]).unwrap();
    assert_eq!(with_dups.edges(), [(0, 1), (1, 2)]);

    // Out-of-range self-loop is rejected before self-loops are skipped.
    let oob_loop = Graph::try_new(4, [(4, 4)]).unwrap_err().to_string();
    assert!(oob_loop.contains("(4, 4)"), "got: {oob_loop}");

    // Out-of-range reversed edge reports the original orientation.
    let oob_rev = Graph::try_new(4, [(4, 1)]).unwrap_err().to_string();
    assert!(oob_rev.contains("(4, 1)"), "got: {oob_rev}");
}

#[test]
fn induced_subgraph_matches_reference_and_meter_across_dense_and_sparse_paths() {
    use crate::meter;

    let offset_grid = |rows: u32, cols: u32, offset: u32| {
        td_fixture::grid_edges(rows, cols)
            .into_iter()
            .map(move |(u, v)| (u + offset, v + offset))
    };

    let big = Graph::new(
        5000,
        offset_grid(10, 10, 0)
            .chain(offset_grid(20, 20, 2000))
            .chain((4900..4999).map(|v| (v, v + 1)))
            .chain([(0, 4999), (50, 2050)]),
    );
    let mut local = LocalIds::new(big.num_vertices() as usize);

    let subsets: Vec<(&str, Vec<u32>)> = vec![
        ("empty", vec![]),
        ("singleton", vec![2005]),
        ("sparse_endpoints", vec![0, 4999]),
        ("sparse_endpoints_rev", vec![4999, 0]),
        (
            "sparse_sorted",
            (0..40).chain(2000..2060).chain(4950..4990).collect(),
        ),
        (
            "sparse_unsorted",
            (4950..4990)
                .rev()
                .chain((0..40).rev())
                .chain(2000..2060)
                .collect(),
        ),
        ("sparse_middle_only", (2010..2050).collect()),
        ("dense_sorted_large", (1900..2700).collect()),
        ("dense_unsorted_large", (1900..2700).rev().collect()),
    ];

    for (name, subset) in subsets {
        let before_ref = meter::units_spent();
        let expected_edges = induced_edges(big.edges(), &subset, &mut local);
        let ref_spent = meter::units_spent() - before_ref;

        let before_sub = meter::units_spent();
        let sub = big.induced_subgraph(&subset).unwrap();
        let sub_spent = meter::units_spent() - before_sub;

        assert_eq!(sub.num_vertices(), subset.len() as u32, "{name}");
        assert_eq!(sub.edges(), expected_edges.as_slice(), "{name}");
        assert_eq!(sub_spent, ref_spent, "{name}: meter mismatch");
    }

    // Also exercise the V <= 4096 dense path directly with sorted and unsorted subsets.
    let small = Graph::new(20, td_fixture::grid_edges(4, 5));
    let mut small_local = LocalIds::new(small.num_vertices() as usize);
    for subset in [
        vec![],
        vec![7],
        vec![0, 1, 5, 6, 19],
        vec![19, 6, 5, 1, 0],
        vec![5, 6, 7, 10, 11, 12],
        vec![12, 7, 10, 5, 11, 6],
    ] {
        let before_ref = meter::units_spent();
        let expected_edges = induced_edges(small.edges(), &subset, &mut small_local);
        let ref_spent = meter::units_spent() - before_ref;

        let before_sub = meter::units_spent();
        let sub = small.induced_subgraph(&subset).unwrap();
        let sub_spent = meter::units_spent() - before_sub;

        assert_eq!(sub.edges(), expected_edges.as_slice());
        assert_eq!(sub_spent, ref_spent);
    }
}

#[test]
fn induced_subgraph_rejects_invalid_inputs_in_order_without_charging() {
    use crate::meter;

    let small = Graph::new(8, [(0, 1), (2, 3), (4, 5)]);
    let large = Graph::new(5000, [(0, 1), (2500, 2501), (4998, 4999)]);

    let mut dense_large_dup: Vec<u32> = (0..700).collect();
    dense_large_dup.push(350);

    let cases: [(&Graph, &[u32], &str); 7] = [
        (&small, &[8], "outside 0..8"),
        (&small, &[1, 1, 8], "occurs more than once"),
        (&small, &[8, 1, 1], "outside 0..8"),
        (&large, &[5000], "outside 0..5000"),
        (&large, &[10, 10, 5000], "occurs more than once"),
        (&large, &[5000, 10, 10], "outside 0..5000"),
        (&large, &dense_large_dup, "occurs more than once"),
    ];

    for (graph, bad, expected) in cases {
        let before = meter::units_spent();
        let err = graph.induced_subgraph(bad).unwrap_err().to_string();
        assert_eq!(meter::units_spent(), before, "error must not charge meter");
        assert!(err.contains(expected), "expected {expected:?}, got: {err}");
    }
}

#[test]
fn induced_subgraph_handles_huge_vertex_count_without_oom() {
    use crate::meter;

    let empty_huge = Graph::new(u32::MAX, []);
    let empty_sub = empty_huge.induced_subgraph(&[]).unwrap();
    assert_eq!(empty_sub.num_vertices(), 0);
    assert!(empty_sub.edges().is_empty());

    let single_sub = empty_huge.induced_subgraph(&[u32::MAX - 1]).unwrap();
    assert_eq!(single_sub.num_vertices(), 1);
    assert!(single_sub.edges().is_empty());

    let pair_sorted = empty_huge.induced_subgraph(&[0, u32::MAX - 1]).unwrap();
    assert_eq!(pair_sorted.num_vertices(), 2);
    assert!(pair_sorted.edges().is_empty());

    let pair_unsorted = empty_huge.induced_subgraph(&[u32::MAX - 1, 0]).unwrap();
    assert_eq!(pair_unsorted.num_vertices(), 2);
    assert!(pair_unsorted.edges().is_empty());

    assert!(
        empty_huge
            .induced_subgraph(&[u32::MAX - 1, u32::MAX - 1])
            .is_err()
    );

    let edged_huge = Graph::new(u32::MAX, [(0, u32::MAX - 1)]);
    let before = meter::units_spent();
    let empty_edged = edged_huge.induced_subgraph(&[]).unwrap();
    assert_eq!(meter::units_spent() - before, 1);
    assert!(empty_edged.edges().is_empty());

    let sorted = edged_huge.induced_subgraph(&[0, u32::MAX - 1]).unwrap();
    assert_eq!(sorted.edges(), [(0, 1)]);

    let unsorted = edged_huge.induced_subgraph(&[u32::MAX - 1, 0]).unwrap();
    assert_eq!(unsorted.edges(), [(0, 1)]);
}
