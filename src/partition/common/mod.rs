//! Shared bookkeeping for graph and hypergraph bisection.
//!
//! Their cut objectives and gain formulas differ. Balance bounds, projection
//! between levels, move rollback, gain queues, stall detection, and the
//! multilevel V-cycle driver do not, so those operations live here without
//! depending on either representation.
//!
//! # Where the two bisectors differ, and why
//!
//! - **What the caller asked for.** The graph bisector's consumers want a
//!   small separator; the hypergraph bisector's want a small hyperedge cut.
//! - **One sweep against best-of-N.** The graph side takes a single
//!   well-refined pass. Minimum edge cut does not correlate with minimum
//!   separator width, so it does not rank whole restarts by edge cut. The
//!   hypergraph side does rank restarts by its stated cut objective. Its
//!   restart and V-cycle counts both scale with the square root of effort.
//! - **Restarts of the initial partition.** Fixed at 4 on the graph side; 6
//!   above 30 vertices and 4 below on the hypergraph side.
//! - **The greedy-growing gain.** The graph side updates a score incrementally
//!   that ranks candidates but is not the cut reduction; the hypergraph side
//!   recomputes the exact gain each step, paying a scan of every unplaced
//!   vertex's incidences for it.
//! - **What a stopped sweep hands back.** Both read the cutoff in the loops
//!   they spend their time in, so both answer a caller's stop flag. The graph
//!   side runs one sweep with V-cycles, keeping the last completed pass if a
//!   V-cycle stops and falling back to the index split only if the first pass
//!   did not finish. The hypergraph side ranks restarts, so it keeps the best
//!   restart that finished (including one stopped during a V-cycle) and falls
//!   back to the index split only when none did.

pub(super) mod balance;
pub(super) mod fm;
pub(super) mod multilevel;

#[cfg(test)]
mod tests;

use std::time::Instant;

use crate::deadline::expired;
use crate::elimination::execution::DeadlinePacer;

/// The cutoff a bisection runs under, and the pacing of its clock reads.
///
/// A bisection is a tree of loops — coarsening levels, refinement passes, the
/// moves inside a pass, the growth of an initial partition — and any of them
/// can be the one running when the cutoff passes, so all of them ask here. The
/// answer is sticky: the first loop to see the cutoff reached sets it, and
/// every enclosing loop reads it and stops too, without another clock read.
///
/// With no cutoff nothing here reads a clock — a caller's stop flag and an
/// enclosing wall cutoff are still read, and neither of those is a clock read
/// until one is set — which is what lets
/// [`multilevel_graph_bisect`](crate::partition::multilevel_graph_bisect) say
/// that one seed gives one bisection.
pub(super) struct BisectionStop {
    deadline: Option<Instant>,
    pacer: DeadlinePacer,
    stopped: bool,
}

impl BisectionStop {
    pub(super) fn new(deadline: Option<Instant>) -> Self {
        Self {
            deadline,
            pacer: DeadlinePacer::new(),
            stopped: false,
        }
    }

    /// Count one iteration and report whether the bisection should stop,
    /// reading the clock as often as the rest of the library does.
    pub(super) fn reached(&mut self) -> bool {
        if !self.stopped && self.pacer.due() && expired(self.deadline) {
            self.stopped = true;
        }
        self.stopped
    }

    /// Whether the cutoff has already stopped this bisection, without counting
    /// an iteration or reading the clock. For the loops that only need to know
    /// whether an inner one gave up.
    pub(super) fn stopped(&self) -> bool {
        self.stopped
    }
}
