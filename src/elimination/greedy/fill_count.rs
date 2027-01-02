//! From-scratch unweighted and weighted fill counting over an
//! [`EliminationGraph`], with reusable stamp scratch.

use std::time::Instant;

use crate::elimination::execution::DeadlinePacer;
use crate::elimination::graph::{EliminationGraph, bump_stamp};

/// Scratch state for min-fill's fill-count computation, reused across calls
/// to avoid reallocating per vertex.
pub(in crate::elimination) struct FillScratch {
    /// Stamp-based marker: `marker[v] == stamp` iff v ∈ current N(v) being
    /// checked. u16 (2 bytes/entry) instead of u32 (4 bytes/entry) halves the
    /// marker footprint — at N=16K the marker goes from 64KB (2×L1) to 32KB
    /// (fits L1), reducing random-access cache pressure in the fill-count
    /// inner loop. Wraparound at u16::MAX triggers a full `fill(0)` reset so
    /// stale stamp values from the previous cycle are never misread.
    marker: Vec<u16>,
    stamp: u16,
}

impl FillScratch {
    pub(in crate::elimination) fn new(n: usize) -> Self {
        FillScratch {
            marker: vec![0; n],
            stamp: 0,
        }
    }

    /// Make room for a graph of `n` vertices, keeping the marks that are
    /// there. A stamp is never 0, so the entries this adds read as unmarked.
    pub(super) fn size_for(&mut self, n: usize) {
        if self.marker.len() < n {
            self.marker.resize(n, 0);
        }
    }

    #[inline]
    fn bump_stamp(&mut self) {
        bump_stamp(&mut self.stamp, &mut self.marker);
    }

    /// Count of fill edges needed to eliminate `v`. Counts edges inside N(v)
    /// via a stamp-marked array in O(|N(v)| + Σ deg(u) for u ∈ N(v)) time,
    /// avoiding an O(|N(v)|²) pair scan.
    ///
    /// Relies on `graph.adj` holding only active vertices — a graph invariant,
    /// not enforced here.
    pub(in crate::elimination) fn fill_count_of(
        &mut self,
        graph: &EliminationGraph,
        v: u32,
    ) -> u64 {
        // Bitset path is O(k · words) vs O(Σdeg) for the marker path below;
        // wins when avg_deg >> words ≈ n/64.
        if graph.bitset_words > 0 {
            crate::meter::charge(
                (graph.degree(v) as u64).saturating_mul(graph.bitset_words as u64),
            );
            return graph.fill_count_of_bs(v);
        }
        let nbrs_v = graph.adj[v as usize].as_slice();
        let k = nbrs_v.len();
        // The marker scan below is O(k + Σ deg(u) for u ∈ N(v)), and is charged
        // as that rather than as `k`: a lazy fill recompute on a dense residual
        // is one of the two places a min-fill candidate spends its budget, the
        // other being `EliminationGraph::eliminate_with_nbrs`. The summation
        // reads k row lengths, not the rows, so it is charged on every run and
        // not only under the meter: the seeding scan paces its deadline reads
        // by this figure, and on a graph whose degrees are as uneven as an
        // incidence graph's nothing cheaper stands in for it.
        let sigma: u64 = nbrs_v
            .iter()
            .map(|&u| graph.adj[u as usize].len() as u64)
            .sum();
        crate::meter::charge(k as u64 + sigma);
        if k < 2 {
            return 0;
        }
        self.bump_stamp();
        let s = self.stamp;
        for &u in nbrs_v {
            self.marker[u as usize] = s;
        }
        // Each edge in the induced subgraph is counted from both endpoints,
        // so `doubled` sums to 2× the true edge count.
        assert!(self.marker.len() >= graph.len());
        // SAFETY: every vertex id stored in `graph.adj` lies in
        // [0, graph.len()) because `EliminationGraph` only stores ids from its
        // vertex range and deactivates vertices rather than renumbering them.
        // `graph.adj.len() == graph.len()`, and the assertion above guarantees
        // `self.marker.len() >= graph.len()`, so both `graph.adj.get_unchecked(u)`
        // and `marker.add(w)` are in bounds. Bounds checks cost ~30% of this
        // loop's instructions (a scalar gather on a u16 marker LLVM won't
        // vectorize).
        let mut doubled = 0u64;
        let marker = self.marker.as_ptr();
        for &u in nbrs_v {
            // SAFETY: `u < graph.adj.len()` by the graph invariant above.
            let adj_u = unsafe { graph.adj.get_unchecked(u as usize) };
            for &w in adj_u.iter() {
                // SAFETY: `w < graph.len() <= self.marker.len()` by the graph
                // invariant and assertion above.
                let m = unsafe { *marker.add(w as usize) };
                doubled += (m == s) as u64;
            }
        }
        let total_pairs = (k as u64) * (k as u64 - 1) / 2;
        total_pairs - doubled / 2
    }

    /// Weighted [`fill_count_of`](Self::fill_count_of) — each missing pair of
    /// neighbours counted as the product of their weights — together with the
    /// total weight of `v`'s live neighbours, for initializing incremental
    /// weighted fill updates. `nbrs` is a scratch buffer.
    pub(super) fn weighted_fill_and_nbr_weight(
        &mut self,
        graph: &EliminationGraph,
        v: u32,
        weights: &[u64],
        nbrs: &mut Vec<u32>,
    ) -> (u64, u64) {
        nbrs.clear();
        graph.collect_live_nbrs_into(v, nbrs);
        if nbrs.is_empty() {
            return (0, 0);
        }
        if nbrs.len() == 1 {
            return (0, weights[nbrs[0] as usize]);
        }
        let (sum, squares) = nbrs.iter().fold((0u64, 0u64), |(s, q), &u| {
            let w = weights[u as usize];
            (s + w, q + w * w)
        });
        // Each edge inside N(v) is met from both of its ends.
        let mut doubled = 0u64;
        if graph.bitset_words > 0 {
            let words = graph.bitset_words;
            let row_v = graph.bitset_slot_of(v) * words;
            let mut met = 0u64;
            for &u in nbrs.iter() {
                let row_u = graph.bitset_slot_of(u) * words;
                let mut around = 0u64;
                for j in 0..words {
                    let mut bits = graph.bitset[row_u + j] & graph.bitset[row_v + j];
                    while bits != 0 {
                        let slot = j * 64 + bits.trailing_zeros() as usize;
                        around += weights[graph.bitset_vertex_at(slot) as usize];
                        met += 1;
                        bits &= bits - 1;
                    }
                }
                doubled += weights[u as usize] * around;
            }
            crate::meter::charge((nbrs.len() * words) as u64 + met);
        } else {
            self.bump_stamp();
            let s = self.stamp;
            for &u in nbrs.iter() {
                self.marker[u as usize] = s;
            }
            let mut read = 0u64;
            for &u in nbrs.iter() {
                let row = &graph.adj[u as usize];
                read += row.len() as u64;
                let around: u64 = row
                    .iter()
                    .filter(|&&x| self.marker[x as usize] == s)
                    .map(|&x| weights[x as usize])
                    .sum();
                doubled += weights[u as usize] * around;
            }
            crate::meter::charge(read);
        }
        ((sum * sum - squares) / 2 - doubled / 2, sum)
    }
}

/// Fill counts for every active vertex, cached once and reused across seeds.
///
/// The count is quadratic in a vertex's degree, so on a graph of a million
/// edges the pass takes seconds. An abortable run reads the clock between
/// vertices: it stops at `deadline`, and it stops on a caller's stop flag
/// whether or not it was given one, which is what makes a long pass answer
/// `SIGTERM`. A run that has to leave a complete decomposition behind is not
/// abortable and the pass runs to the end.
///
/// `None` when the pass stopped, so it leaves no cache behind.
pub(in crate::elimination) fn initial_fill(
    graph: &EliminationGraph,
    deadline: Option<Instant>,
    abortable: bool,
    mut count: impl FnMut(u32) -> u64,
) -> Option<Vec<u64>> {
    let mut pacer = DeadlinePacer::new();
    let mut counts = Vec::with_capacity(graph.len());
    for (vertex, &active) in graph.active.iter().enumerate() {
        if !active {
            counts.push(0);
            continue;
        }
        if abortable && pacer.due() && crate::deadline::expired(deadline) {
            return None;
        }
        counts.push(count(vertex as u32));
    }
    Some(counts)
}
