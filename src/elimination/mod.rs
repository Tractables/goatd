//! Elimination-order tree decompositions: safe-reduction preprocessing, then
//! an elimination order, then the bag tree that order induces.
//!
//! Every construction starts from the same preprocessing and then picks an
//! order — greedily, or from a separator recursion, or from a cardinality
//! search. [`Order`] holds them all:
//!
//!   * **min-fill** ([`Order::MinFill`]), **relative fill**
//!     ([`Order::RelativeFill`]), and **min-degree** ([`Order::MinDegree`]) —
//!     the deterministic greedy orders, ties broken by a seeded salt.
//!   * **ranked orders** — caller-supplied ranks break ties in
//!     [`Order::MinFillRanked`] and [`Order::MinFillWeighted`] (which counts
//!     each fill edge as the product of its endpoints' weights), or fix the
//!     order directly in [`Order::Ranked`].
//!   * **weighted tie-set sampling** — [`Order::MinFillSampled`],
//!     [`Order::MinDegreeSampled`], and [`Order::FillDegreeSampled`], drawing
//!     from the minimum-score tie set by per-vertex weights. These are the
//!     orders the portfolios run.
//!   * **nested dissection** ([`Order::NestedDissection`]) via
//!     [`multilevel_graph_bisect`](crate::partition::multilevel_graph_bisect),
//!     separating on a König-Egerváry minimum vertex cover.
//!   * **minimal triangulation** ([`Order::MinimalTriangulation`]) — the MCS-M
//!     numbering, which fills the residual to a triangulation no added edge
//!     can be dropped from.
//!   * **maximum cardinality** ([`Order::MaximumCardinality`]) — the plain MCS
//!     numbering, the same search with a shorter reach and no minimality
//!     guarantee.
//!
//! [`decompose`] runs one order once. [`trace`] runs one over every vertex,
//! unreduced, and returns the order it took and each vertex's neighbours when
//! it went rather than the decomposition. [`crate::portfolio`] combines
//! several orders, [`crate::decomposition::refine_with_flowcutter`] improves an
//! existing decomposition with FlowCutter separators, and
//! [`crate::decomposition::minimalize_triangulation`] drops the fill edges its
//! bags do not need.

use std::time::Duration;

pub(crate) mod build_td;
pub(crate) mod engine;
pub(crate) mod execution;
mod graph;
mod greedy;
pub(crate) mod minimal_triangulation;
mod nested_dissection;
mod order;
mod preprocess;
mod vertex_cover_separator;

#[cfg(test)]
mod tests;

mod prepared;
pub use prepared::{Cutoff, Preparation, Prepared, RunConfig, RunOutcome};

mod trace;
pub use trace::{Trace, TraceOutcome, trace};

pub use order::Order;

/// Run one elimination order over `graph` and return its tree decomposition.
///
/// `seed` drives the tie-breaking salt for [`Order::MinFill`],
/// [`Order::RelativeFill`], [`Order::MinDegree`], and
/// [`Order::NestedDissection`], and the random draws for the sampled orders;
/// one seed gives one decomposition. The ranked orders
/// ([`Order::MinFillRanked`], [`Order::MinFillWeighted`], [`Order::Ranked`])
/// and the cardinality-search orders ([`Order::MinimalTriangulation`],
/// [`Order::MaximumCardinality`]) ignore `seed`. Any per-vertex `weights` or
/// `ranks` slice carried by `order` must have one entry per vertex of `graph`.
///
/// `soft_budget`, measured from before preprocessing, sets two cutoffs.
/// Deterministic greedy orders switch to cheaper stale-heap scoring on small
/// residuals at the first cutoff and stop on large ones; the remaining orders
/// continue unchanged. At twice the budget, every order stops and puts each
/// unfinished residual component in one bag, so a valid result is always
/// produced without quadratic deadline output. `None` runs to completion.
/// Use [`Prepared::run`] to distinguish a finished run from
/// [`RunOutcome::CompletedAtDeadline`].
///
/// # Errors
///
/// Returns an error when an order's weight or rank slice length differs from
/// the graph vertex count, when [`Order::MinFillWeighted`] weights are zero
/// or sum to at least `2^32`, or when the budget cannot be represented as a
/// deadline.
pub fn decompose(
    graph: &crate::Graph,
    order: Order<'_>,
    seed: u64,
    soft_budget: Option<Duration>,
) -> Result<crate::TreeDecomposition, crate::Error> {
    prepared::validate_order(graph, order)?;
    let deadlines = crate::deadline::staged(crate::meter::now(), soft_budget, None, "elimination")?;
    let mut prepared = Prepared::at_deadline(graph, deadlines.soft);
    match prepared.run_at(order, seed, RunConfig::default(), deadlines)? {
        RunOutcome::Completed(tree) | RunOutcome::CompletedAtDeadline(_, tree) => Ok(tree),
        RunOutcome::DeadlineAborted(_) | RunOutcome::WidthAborted => {
            unreachable!("a deadline-completing, unbounded run must produce a decomposition")
        }
    }
}
