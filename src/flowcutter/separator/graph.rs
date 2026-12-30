//! The static graph the separator search runs on: an undirected edge list
//! turned into paired directed arcs, with CSR out-arc ranges per vertex and,
//! for each arc, the id of its reverse.
//!
//! Built once per separator computation and read-only after that — the flow
//! lives in the cutter, and the vertex-split graph the search actually
//! traverses is derived from these ids arithmetically in `expanded`.
//!
//! Arcs are sorted by `(tail, head)` and every arc has its reverse present:
//! `back_arc` maps each arc to its reverse within that ordering, and the arc
//! numbering is the index space `expanded` maps onto. Neither survives a
//! reordering of the arc arrays.

pub(super) struct OrigGraph {
    pub(super) n: u32,
    /// `tail.len()`, which every `expanded` index computation needs. Stored
    /// rather than recomputed so those reads stay a field load.
    pub(super) arc_count: u32,
    /// Directed arc tails (length 2*|E_undirected|), sorted by (tail, head).
    pub(super) tail: Vec<u32>,
    /// Directed arc heads (length 2*|E_undirected|), parallel to `tail`.
    pub(super) head: Vec<u32>,
    /// `back_arc[a]` is the arc id of (head[a], tail[a]).
    pub(super) back_arc: Vec<u32>,
    /// CSR offsets: `out_arc_offsets[v]..out_arc_offsets[v + 1]` is the arc-id
    /// range leaving `v`.
    out_arc_offsets: Vec<u32>,
}

impl OrigGraph {
    pub(super) fn build(n: u32, edges: &[(u32, u32)]) -> Option<Self> {
        if edges.is_empty() {
            return None;
        }
        if is_canonical(n, edges) {
            return Some(Self::build_canonical(n, edges));
        }
        Some(Self::build_unsorted(n, edges))
    }

    /// Build the CSR in two `O(n + m)` passes when `edges` is already
    /// canonical (strictly ascending `(u, v)` with `u < v < n`): for each
    /// vertex `x`, edges `(u, x)` with `u < x` arrive before edges `(x, v)`
    /// with `x < v`, each in ascending neighbour order, so every row is sorted
    /// on write and each arc pair records its reverse directly.
    fn build_canonical(n: u32, edges: &[(u32, u32)]) -> Self {
        let mut out_arc_offsets = vec![0u32; (n + 1) as usize];
        for &(u, v) in edges {
            out_arc_offsets[(u + 1) as usize] += 1;
            out_arc_offsets[(v + 1) as usize] += 1;
        }
        for v in 1..=n as usize {
            out_arc_offsets[v] += out_arc_offsets[v - 1];
        }

        let arc_count = edges.len() * 2;
        let mut cursor = out_arc_offsets[..n as usize].to_vec();
        let mut tail = vec![0u32; arc_count];
        let mut head = vec![0u32; arc_count];
        let mut back_arc = vec![0u32; arc_count];
        for &(u, v) in edges {
            let forward = cursor[u as usize] as usize;
            cursor[u as usize] += 1;
            let reverse = cursor[v as usize] as usize;
            cursor[v as usize] += 1;

            tail[forward] = u;
            head[forward] = v;
            back_arc[forward] = reverse as u32;

            tail[reverse] = v;
            head[reverse] = u;
            back_arc[reverse] = forward as u32;
        }

        OrigGraph {
            n,
            arc_count: arc_count as u32,
            tail,
            head,
            back_arc,
            out_arc_offsets,
        }
    }

    fn build_unsorted(n: u32, edges: &[(u32, u32)]) -> Self {
        let mut arcs: Vec<(u32, u32)> = Vec::with_capacity(edges.len() * 2);
        for &(u, v) in edges {
            debug_assert!(u < n && v < n && u != v);
            arcs.push((u, v));
            arcs.push((v, u));
        }

        arcs.sort_unstable();
        arcs.dedup();

        let arc_count = arcs.len();
        let mut tail = Vec::with_capacity(arc_count);
        let mut head = Vec::with_capacity(arc_count);
        for (u, v) in arcs {
            tail.push(u);
            head.push(v);
        }

        // Depends on `tail` already sorted by (tail, head) from the sort above.
        let mut out_arc_offsets = vec![0u32; (n + 1) as usize];
        for &t in &tail {
            out_arc_offsets[(t + 1) as usize] += 1;
        }
        for v in 1..=n as usize {
            out_arc_offsets[v] += out_arc_offsets[v - 1];
        }

        let mut back_arc = vec![0u32; arc_count];
        for i in 0..arc_count {
            let u = tail[i];
            let v = head[i];
            let lo = out_arc_offsets[v as usize] as usize;
            let hi = out_arc_offsets[(v + 1) as usize] as usize;
            let slice = &head[lo..hi];
            let pos = slice.binary_search(&u).expect("symmetric graph");
            back_arc[i] = (lo + pos) as u32;
        }

        OrigGraph {
            n,
            arc_count: arc_count as u32,
            tail,
            head,
            back_arc,
            out_arc_offsets,
        }
    }

    #[inline]
    pub(super) fn out_arcs(&self, v: u32) -> std::ops::Range<u32> {
        self.out_arc_offsets[v as usize]..self.out_arc_offsets[v as usize + 1]
    }
}

pub(super) fn is_connected(g: &OrigGraph) -> bool {
    if g.n == 0 {
        return false;
    }
    let mut seen = vec![false; g.n as usize];
    let mut stack = vec![0u32];
    seen[0] = true;
    let mut count = 1u32;
    while let Some(v) = stack.pop() {
        for a in g.out_arcs(v) {
            let h = g.head[a as usize];
            if !seen[h as usize] {
                seen[h as usize] = true;
                count += 1;
                stack.push(h);
            }
        }
    }
    count == g.n
}

fn is_canonical(n: u32, edges: &[(u32, u32)]) -> bool {
    let mut prev: Option<(u32, u32)> = None;
    for &(u, v) in edges {
        if u >= v || v >= n || prev.is_some_and(|p| p >= (u, v)) {
            return false;
        }
        prev = Some((u, v));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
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

            let mut reversed: Vec<(u32, u32)> =
                canonical.iter().rev().map(|&(u, v)| (v, u)).collect();
            if let Some(&first) = canonical.first() {
                reversed.push(first);
            }
            assert!(!is_canonical(n, &reversed));
            let via_fallback = OrigGraph::build(n, &reversed).expect("non-empty graph");
            assert_same_graph(&fast, &via_fallback);
        }
        assert!(OrigGraph::build(5, &[]).is_none());
    }
}
