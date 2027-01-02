//! Min-degree elimination: repeatedly remove the active vertex of lowest
//! current degree. The ordinary form breaks ties by the caller's salt and
//! then by vertex id; the update-order form replaces the salt with a counter
//! that advances every time a vertex is refiled, so the vertex whose degree
//! changed longest ago goes first.
//!
//! One instantiation of the deterministic greedy skeleton in `deterministic`.
//! The elimination engine runs it as a candidate of the elimination portfolio;
//! the bags it emits through the sink are what a tree decomposition is built
//! from.

use std::time::Instant;

use super::ElimEntry;
use super::degree_queue::DegreeQueue;
use super::deterministic::{AfterElim, ElimPolicy, Seeded, eliminate_greedy};
use crate::elimination::execution::{ElimExit, ElimSink, ElimStop};
use crate::elimination::graph::EliminationGraph;

/// Queue entry for min-degree: the vertex and the degree it was filed under.
/// The queue keeps one entry per active vertex and orders them itself, so an
/// entry carries no ordering key of its own.
struct DegEntry {
    vertex: u32,
    degree: u64,
}

impl ElimEntry for DegEntry {
    fn vertex(&self) -> u32 {
        self.vertex
    }
    fn snapshot(&self) -> u64 {
        self.degree
    }
}

/// Greedy min-degree: rank by current degree, break ties by salt. Degree is a
/// small integer and changes only for the neighbours of the vertex just
/// eliminated, so the queue is a bucket per degree and an elimination refiles
/// its neighbours in place.
struct MinDegree<'a> {
    queue: DegreeQueue,
    salt: &'a [u32],
    update_order_ties: bool,
    next_update: u64,
}

fn next_tie_key(update_order_ties: bool, next_update: &mut u64, salt: &[u32], v: u32) -> u64 {
    if update_order_ties {
        let update = *next_update;
        *next_update += 1;
        update
    } else {
        salt[v as usize] as u64
    }
}

impl ElimPolicy for MinDegree<'_> {
    type Entry = DegEntry;

    const CHEAP_MODE: bool = true;
    // Scoring is a single lookup either way, but the elimination is not: on a
    // dense residual it tests every pair of neighbours for an existing edge,
    // and against rows that is the degree squared probes while against a
    // bitset it is the degree times the row's words.
    const MAINTAIN_BITSET: bool = true;
    // Ranking by degree says nothing about whether N(v) is already a clique.
    const ZERO_SCORE_IS_SIMPLICIAL: bool = false;

    fn pop(&mut self) -> Option<DegEntry> {
        self.queue
            .pop_min()
            .map(|(degree, _, vertex)| DegEntry { vertex, degree })
    }

    fn push(&mut self, _: &EliminationGraph, v: u32, score: u64) {
        let tie = next_tie_key(self.update_order_ties, &mut self.next_update, self.salt, v);
        self.queue.set(v, score, tie);
    }

    fn seed(
        &mut self,
        graph: &mut EliminationGraph,
        _: Option<Instant>,
        _: Option<Instant>,
    ) -> Seeded {
        for v in 0..graph.len() {
            if graph.active[v] {
                self.push(graph, v as u32, graph.degree(v as u32) as u64);
            }
        }
        Seeded::Ready
    }

    /// Refile the neighbours whose degree the elimination changed — the only
    /// vertices it can have changed, and only those of them the fill did not
    /// leave at the same degree. Each is one removal and one insert in the
    /// queue, not a second entry left to be discarded later.
    ///
    /// Skipping a neighbour whose degree came out unchanged preserves its
    /// earlier update-order key.
    ///
    /// In cheap mode score maintenance is off: the queue keeps whatever
    /// degrees it last recorded and the remaining vertices come out in that
    /// stale order.
    fn after_eliminate(
        &mut self,
        graph: &EliminationGraph,
        _: u32,
        nbrs: &[u32],
        cheap_mode: bool,
        _: Option<Instant>,
        _: bool,
    ) -> AfterElim {
        if !cheap_mode {
            for &vertex in nbrs {
                if graph.active[vertex as usize] {
                    let degree = graph.degree(vertex) as u64;
                    if self.queue.degree_of(vertex) != Some(degree) {
                        self.push(graph, vertex, degree);
                    }
                }
            }
        }
        AfterElim::Continue
    }
}

/// Pure min-degree elimination. The ordinary form ranks by
/// `(degree, salt, vertex)`; the update-order form replaces the salt with a
/// monotonically increasing key whenever a changed neighbour is refiled.
/// Both are cheaper than min-fill because they skip fill recomputation.
pub(in crate::elimination) fn eliminate_min_degree(
    graph: &mut EliminationGraph,
    salt: &[u32],
    update_order_ties: bool,
    sink: ElimSink<'_>,
    stop: ElimStop,
) -> ElimExit {
    let n = graph.len();
    assert_eq!(salt.len(), n);
    let mut policy = MinDegree {
        queue: DegreeQueue::new(n),
        salt,
        update_order_ties,
        next_update: 0,
    };
    eliminate_greedy(&mut policy, graph, sink, stop)
}
