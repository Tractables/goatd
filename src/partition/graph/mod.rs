//! Multilevel graph bisection (Karypis & Kumar, SIAM 1998): recursive-bisection
//! partitioner for `nparts=2`.
//!
//! Three phases, one per submodule: `coarsen` contracts the graph down to a few
//! dozen vertices, `initial` partitions that, `refine` improves the partition on
//! the way back up. `multilevel_pass` drives all three.
//!
//! The result is a partition, not a separator. Nested dissection converts its
//! crossing edges to a vertex separator before building an elimination order.
//!
//! Sibling of
//! [`multilevel_hypergraph_bisect`](crate::partition::multilevel_hypergraph_bisect).
//! The two share pass bookkeeping. Their gain calculations stay separate
//! because edge cuts and hyperedge cuts change differently when a vertex
//! moves. The other differences are listed in the shared bookkeeping module.

use std::time::Instant;

use crate::partition::Bisection;
use crate::partition::common::BisectionStop;
use crate::partition::common::balance::{index_split, tiny_bisection, validate_max_imbalance};
use crate::partition::common::multilevel::{
    MIN_COARSEN_SIZE, MultilevelTarget, max_vcycles, multilevel_bisect_once,
};
use crate::rng::{Xorshift64, bisector_stream, restart_seed};
use crate::{Error, Graph};

mod coarsen;
mod csr;
mod initial;
mod refine_fm;

#[cfg(test)]
mod tests;

use coarsen::coarsen_one_level;
use csr::{CsrGraph, build_csr};
use initial::{edge_cut, initial_partition};
use refine_fm::{FmScratch, refine_finest_level, refine_level};

const MAX_BISECTION_EDGES: usize = u32::MAX as usize / 2;

fn validate_size(num_edges: usize) -> Result<(), Error> {
    if num_edges > MAX_BISECTION_EDGES {
        return Err(Error::TooLarge(format!(
            "graph has {num_edges} edges; multilevel bisection supports at most {MAX_BISECTION_EDGES}"
        )));
    }
    Ok(())
}

/// Controls one multilevel graph bisection.
#[derive(Clone, Copy, Debug, PartialEq)]
#[must_use]
pub struct GraphBisectionConfig {
    max_imbalance: f64,
    seed: u64,
}

impl GraphBisectionConfig {
    /// Configure a bisection. `max_imbalance` is the allowed deviation from a
    /// half-and-half split, in `0.0..=0.5`; `seed` selects the deterministic
    /// RNG stream.
    ///
    /// At `0.0` on an even vertex count, any single move breaks the tolerance,
    /// so the move-based refinement can do nothing and the result is the
    /// initial partition brought to balance.
    pub fn new(max_imbalance: f64, seed: u64) -> Self {
        Self {
            max_imbalance,
            seed,
        }
    }
}

impl MultilevelTarget for CsrGraph {
    type Scratch = FmScratch;

    fn num_vertices(&self) -> usize {
        CsrGraph::num_vertices(self)
    }

    fn coarsen_one(&self, rng: &mut Xorshift64, part: Option<&[u8]>) -> Option<(Self, Vec<u32>)> {
        coarsen_one_level(self, MIN_COARSEN_SIZE, rng, part)
            .map(|level| (level.graph, level.mapping))
    }

    fn initial_partition(
        &self,
        rng: &mut Xorshift64,
        max_imbalance: f64,
        scratch: &mut FmScratch,
        stop: &mut BisectionStop,
    ) -> Vec<u8> {
        initial_partition(self, rng, max_imbalance, scratch, stop)
    }

    fn refine_level(
        &self,
        part: &mut [u8],
        max_imbalance: f64,
        scratch: &mut FmScratch,
        stop: &mut BisectionStop,
    ) {
        refine_level(self, part, max_imbalance, scratch, stop);
    }

    fn refine_finest_level(
        &self,
        part: &mut [u8],
        max_imbalance: f64,
        scratch: &mut FmScratch,
        stop: &mut BisectionStop,
    ) {
        refine_finest_level(self, part, max_imbalance, scratch, stop);
    }

    fn cut(&self, part: &[u8]) -> u64 {
        edge_cut(self, part)
    }
}

/// Multilevel 2-way bisection of a simple graph: one pass, refined by V-cycles.
/// The result contains both sides for any graph with at least two vertices.
///
/// `config.max_imbalance` bounds each side at
/// `ceil((0.5 + max_imbalance) * num_vertices)`. `config.seed` selects the RNG
/// stream; nothing here reads a clock, so one seed gives one bisection.
///
/// One pass and not a best-of-N over restarts: minimum edge cut does not
/// correlate with minimum separator width, so ranking whole restarts by edge
/// cut does not give a better separator.
///
/// A caller that sets [`crate::stop_flag`] gets the last completed pass, or the
/// index split — the first half of the vertices against the second — if the
/// first pass did not finish.
///
/// # Errors
///
/// Returns an error when the imbalance is outside `0.0..=0.5` or the CSR arc
/// count does not fit in `u32`.
pub fn multilevel_graph_bisect(
    graph: &Graph,
    config: GraphBisectionConfig,
) -> Result<Bisection, Error> {
    Ok(multilevel_graph_bisect_until(graph, config, None)?
        .unwrap_or_else(|| Bisection::new(index_split(graph.num_vertices as usize))))
}

/// [`multilevel_graph_bisect`] under a cutoff: `None` where the cutoff passed
/// before a partition was finished, so that the caller can fall back rather
/// than use a half-refined one.
///
/// The cutoff is read from the loops the sweep spends its time in, so a stop
/// costs at most one coarsening level, one refinement pass's setup scan, or a
/// short run of moves. Every other argument means what it does there, and with
/// `deadline` at `None` this is that function.
pub(crate) fn multilevel_graph_bisect_until(
    graph: &Graph,
    config: GraphBisectionConfig,
    deadline: Option<Instant>,
) -> Result<Option<Bisection>, Error> {
    validate_max_imbalance(config.max_imbalance, "graph-bisection")?;
    validate_size(graph.edges.len())?;
    let n = graph.num_vertices as usize;
    if let Some(part) = tiny_bisection(n) {
        return Ok(Some(Bisection::new(part)));
    }

    let graph = build_csr(n, &graph.edges);

    if graph.neighbors.is_empty() {
        return Ok(Some(Bisection::new(index_split(n))));
    }

    let mut scratch = FmScratch::new();
    let mut stop = BisectionStop::new(deadline);

    let mut rng = bisector_stream(restart_seed(config.seed, 0));
    let num_vcycles = max_vcycles(graph.num_vertices());
    Ok(multilevel_bisect_once(
        &graph,
        num_vcycles,
        &mut rng,
        config.max_imbalance,
        &mut scratch,
        &mut stop,
    )
    .map(Bisection::new))
}
