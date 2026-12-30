//! Limits and output records shared by elimination-based constructions.

use std::time::Instant;

use super::graph::EliminationGraph;
use crate::deadline::expired;

// The cutoff a core reports is the one the public run outcome carries, so
// there is one enum for both. The distinction is the caller's, not the core's:
// a core that stops at the soft cutoff has spent the construction budget it
// was given, while the portfolio around it still has hard-deadline time for
// another candidate. A core that stops at the hard cutoff leaves no time for
// anything.
pub(crate) use super::prepared::Cutoff;

/// Ceiling on the number of loop iterations between deadline reads, for a loop
/// whose work the meter is not charged for.
const DEADLINE_CHECK_STRIDE: u32 = 64;

/// Work that may pass between deadline reads, in the units the meter charges:
/// one millisecond's worth at the meter's rate.
const DEADLINE_CHECK_UNITS: u64 = crate::meter::UNITS_PER_MS;

/// Decides when a loop should read the deadline, from the work charged since
/// the last read.
///
/// A count of iterations is the wrong interval where one iteration can cost as
/// much as thousands of others: scoring one vertex of a dense residual for
/// min-fill runs into milliseconds, and 64 of those carried runs seconds past
/// their hard deadline. The work every operation charges [`crate::meter`] is
/// already the library's own measure of cost, so the pacer asks for the clock
/// once a millisecond's worth of it has been charged. The iteration count stays
/// as a ceiling, so a loop that charges nothing still reads the clock every 64
/// steps.
///
/// The elimination loops are not the only users:
/// [`crate::decomposition::minimalize_triangulation`] paces its own loops with
/// this so every construction in the library reads the clock on the same rule.
pub(crate) struct DeadlinePacer {
    steps: u32,
    mark: u64,
}

impl DeadlinePacer {
    /// The first [`due`](Self::due) reads the clock, so a loop that finishes
    /// inside one stride still honours a deadline that had already passed
    /// when it started.
    pub(crate) fn new() -> Self {
        Self {
            steps: DEADLINE_CHECK_STRIDE,
            mark: crate::meter::units_spent(),
        }
    }

    /// Count one iteration and report whether the deadline should be read.
    #[inline]
    pub(crate) fn due(&mut self) -> bool {
        self.steps += 1;
        let spent = crate::meter::units_spent();
        if self.steps >= DEADLINE_CHECK_STRIDE
            || spent.saturating_sub(self.mark) >= DEADLINE_CHECK_UNITS
        {
            self.steps = 0;
            self.mark = spent;
            return true;
        }
        false
    }
}

/// Conditions that can change or stop an elimination run.
///
/// Deterministic greedy orders use `soft_deadline` to switch to cheaper
/// scoring. `hard_deadline` stops every order. `width_bound` lets a portfolio
/// stop a candidate once it cannot improve the best width already found.
#[derive(Clone, Copy, Default)]
pub(crate) struct ElimStop {
    pub(crate) soft_deadline: Option<Instant>,
    pub(crate) hard_deadline: Option<Instant>,
    pub(crate) width_bound: Option<u32>,
}

/// How an elimination run ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ElimExit {
    Complete,
    DeadlineReached(Cutoff),
    WidthLimitExceeded,
}

/// Whether a newly emitted bag is already too wide to improve `bound`.
#[inline]
pub(super) fn exceeds_width_bound(bag_len: usize, bound: Option<u32>) -> bool {
    matches!(bound, Some(b) if bag_len.saturating_sub(1) > b as usize)
}

/// Bags and elimination ranks produced by one or more consecutive phases.
///
/// Appending through [`ElimSteps::sink`] keeps the two records synchronized
/// and continues step numbering across preprocessing and order construction.
/// A record that continues another holds only the steps after it and numbers
/// them from `base`, so a run does not copy the preprocessing prefix it
/// continues from; the two are joined once the run has something to build.
#[derive(Clone, Default)]
pub(super) struct ElimSteps {
    /// Each entry is the eliminated vertex followed by its live neighbours.
    pub(super) bags: Vec<Vec<u32>>,
    /// `(vertex, step)` for every eliminated vertex.
    pub(super) rank_pairs: Vec<(u32, usize)>,
    /// The step the first entry of `bags` stands at.
    base: usize,
}

impl ElimSteps {
    /// An empty record whose steps follow `prefix`'s.
    pub(super) fn after(prefix: &ElimSteps) -> Self {
        Self {
            bags: Vec::new(),
            rank_pairs: Vec::new(),
            base: prefix.next_step(),
        }
    }

    /// The step the next recorded bag takes.
    pub(super) fn next_step(&self) -> usize {
        self.base + self.bags.len()
    }

    pub(super) fn sink(&mut self) -> ElimSink<'_> {
        let start_step = self.next_step();
        ElimSink::new(&mut self.bags, &mut self.rank_pairs, start_step)
    }

    /// Append component-local steps after translating vertices through `comp`
    /// to `bags`, whose first entry stands at step `base`.
    pub(super) fn append_reindexed(
        self,
        comp: &[u32],
        base: usize,
        bags: &mut Vec<Vec<u32>>,
        rank: &mut [u32],
    ) {
        let base = base + bags.len();
        for mut bag in self.bags {
            for v in &mut bag {
                *v = comp[*v as usize];
            }
            bags.push(bag);
        }
        for (local_v, step) in self.rank_pairs {
            rank[comp[local_v as usize] as usize] = (base + step) as u32;
        }
    }
}

/// Appends one bag and its matching elimination rank as a single operation.
pub(super) struct ElimSink<'a> {
    bags: &'a mut Vec<Vec<u32>>,
    ranks: &'a mut Vec<(u32, usize)>,
    step: usize,
}

impl<'a> ElimSink<'a> {
    pub(super) fn new(
        bags: &'a mut Vec<Vec<u32>>,
        ranks: &'a mut Vec<(u32, usize)>,
        start_step: usize,
    ) -> Self {
        Self {
            bags,
            ranks,
            step: start_step,
        }
    }

    #[inline]
    pub(super) fn record(&mut self, vertex: u32, bag: Vec<u32>) {
        self.bags.push(bag);
        self.ranks.push((vertex, self.step));
        self.step += 1;
    }
}

/// Return the active vertices in their original index order.
pub(super) fn active_vertices(graph: &EliminationGraph) -> Vec<u32> {
    (0..graph.len() as u32)
        .filter(|&v| graph.active[v as usize])
        .collect()
}

/// The active residual as its own graph: the active vertices in index order,
/// and one adjacency list per vertex over positions in that list.
///
/// Preprocessing may leave the list representation stale after switching to
/// bitsets, so the neighbours are read through the representation-neutral
/// accessor rather than from `adj`.
pub(super) fn residual_edges(graph: &EliminationGraph) -> (Vec<u32>, Vec<Vec<u32>>) {
    let active = active_vertices(graph);
    let mut local_of = vec![u32::MAX; graph.len()];
    for (index, &vertex) in active.iter().enumerate() {
        local_of[vertex as usize] = index as u32;
    }
    let mut neighbours = Vec::new();
    let adjacency = active
        .iter()
        .map(|&vertex| {
            neighbours.clear();
            graph.collect_live_nbrs_into(vertex, &mut neighbours);
            neighbours
                .iter()
                .map(|&neighbour| local_of[neighbour as usize])
                .collect()
        })
        .collect();
    (active, adjacency)
}

/// Snapshot `v`'s live neighbours into `nbrs_buf` and build the bag its
/// elimination emits: `v` first, then those neighbours.
pub(super) fn take_bag(graph: &EliminationGraph, v: u32, nbrs_buf: &mut Vec<u32>) -> Vec<u32> {
    nbrs_buf.clear();
    graph.collect_live_nbrs_into(v, nbrs_buf);
    let mut bag = Vec::with_capacity(nbrs_buf.len() + 1);
    bag.push(v);
    bag.extend_from_slice(nbrs_buf);
    bag
}

/// Eliminate the active vertices in the given order, recording one bag per
/// step. Vertices already gone are skipped, so a caller may hand over an order
/// covering more than the residual.
pub(super) fn eliminate_in_order(
    graph: &mut EliminationGraph,
    order: impl IntoIterator<Item = u32>,
    sink: &mut ElimSink<'_>,
    stop: ElimStop,
) -> ElimExit {
    let mut pacer = DeadlinePacer::new();
    let mut neighbours = Vec::new();
    for vertex in order {
        if !graph.active[vertex as usize] {
            continue;
        }
        if pacer.due() && expired(stop.hard_deadline) {
            return ElimExit::DeadlineReached(Cutoff::Hard);
        }
        let bag = take_bag(graph, vertex, &mut neighbours);
        // Checked before the elimination: a run past the bound is discarded,
        // and the fill of a vertex over it can be the square of its bag.
        if exceeds_width_bound(bag.len(), stop.width_bound) {
            return ElimExit::WidthLimitExceeded;
        }
        graph.eliminate_with_nbrs(vertex, &neighbours);
        sink.record(vertex, bag);
    }
    ElimExit::Complete
}
