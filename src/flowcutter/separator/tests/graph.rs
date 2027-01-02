use super::super::graph::{OrigGraph, is_canonical};
use crate::rng::search_stream;

fn assert_same_graph(a: &OrigGraph, b: &OrigGraph) {
    assert_eq!(a.n, b.n);
    assert_eq!(a.arc_count, b.arc_count);
    assert_eq!(a.tail, b.tail);
    assert_eq!(a.head, b.head);
    assert_eq!(a.back_arc, b.back_arc);
    assert_eq!(a.out_arc_offsets, b.out_arc_offsets);
}

#[test]
fn canonical_csr_matches_unsorted_build() {
    for (seed, n, numerator) in [(0u64, 12u32, 6u32), (1, 35, 3), (2, 70, 2)] {
        let mut rng = search_stream(seed);
        let mut canonical = Vec::new();
        for u in 0..n {
            for v in u + 1..n {
                if rng.next_u32() % 16 < numerator {
                    canonical.push((u, v));
                }
            }
        }
        assert!(is_canonical(n, &canonical));
        let fast = OrigGraph::build(n, &canonical).expect("non-empty graph");
        let reference = OrigGraph::build_unsorted(n, &canonical);
        assert_same_graph(&fast, &reference);

        let mut reversed: Vec<(u32, u32)> = canonical.iter().rev().map(|&(u, v)| (v, u)).collect();
        if let Some(&first) = canonical.first() {
            reversed.push(first);
        }
        assert!(!is_canonical(n, &reversed));
        let via_fallback = OrigGraph::build(n, &reversed).expect("non-empty graph");
        assert_same_graph(&fast, &via_fallback);
    }
    assert!(OrigGraph::build(5, &[]).is_none());
}
