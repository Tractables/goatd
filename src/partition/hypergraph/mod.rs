//! Multilevel hypergraph bisection (Karypis & Kumar, 1998); two parts only.
//!
//! A hyperedge is charged to the cut once no matter how many of its vertices
//! straddle the split, where a graph in which the same set becomes a clique of
//! pairwise edges charges it once per cut pair.
//!
//! Four phases, one per submodule: `coarsen` contracts the hypergraph down,
//! `initial` partitions the coarsest level, `refine_fm` improves a partition by
//! single moves, `refine_flow` improves it by re-cutting a whole corridor at
//! once. `multilevel_pass` drives them.
//!
//! Sibling of
//! [`multilevel_graph_bisect`](crate::partition::multilevel_graph_bisect).
//! The two share pass bookkeeping. Their gain calculations stay separate
//! because edge cuts and hyperedge cuts change differently when a vertex
//! moves. The other differences are listed in the shared bookkeeping module.

mod coarsen;
mod initial;
mod model;
mod refine_flow;
mod refine_fm;

#[cfg(test)]
mod tests;

use coarsen::coarsen_one_level;
use initial::{hyperedge_cut, initial_partition};
use refine_flow::refine_finest_level;
use refine_fm::{FmScratch, refine_level};

use crate::Error;
use crate::partition::Bisection;
use crate::partition::common::BisectionStop;
use crate::partition::common::balance::{index_split, tiny_bisection, validate_max_imbalance};
use crate::partition::common::multilevel::{
    MIN_COARSEN_SIZE, MultilevelTarget, max_vcycles, multilevel_bisect_once,
};
use crate::rng::{Xorshift64, bisector_stream, restart_seed};

const MAX_EFFORT: f64 = 100.0;

pub use model::Hypergraph;

/// Controls one multilevel hypergraph bisection.
#[derive(Clone, Copy, Debug, PartialEq)]
#[must_use]
pub struct HypergraphBisectionConfig {
    max_imbalance: f64,
    seed: u64,
    effort: f64,
}

impl HypergraphBisectionConfig {
    /// Configure a bisection at the baseline effort. `max_imbalance` is the
    /// allowed deviation from a half-and-half split, in `0.0..=0.5`; `seed`
    /// selects the deterministic RNG streams.
    ///
    /// At `0.0` on an even vertex count, any single move breaks the tolerance,
    /// so the move-based refinement can do nothing and the result is the
    /// initial partition brought to balance.
    pub fn new(max_imbalance: f64, seed: u64) -> Self {
        Self {
            max_imbalance,
            seed,
            effort: 1.0,
        }
    }

    /// Scale the number of restarts and V-cycles. The baseline is `1.0`; valid
    /// values are positive and at most 100.
    pub fn with_effort(mut self, effort: f64) -> Self {
        self.effort = effort;
        self
    }
}

/// Independent restarts of the whole multilevel sweep, each on its own RNG
/// stream, with the best hyperedge cut kept.
///
/// The effort budget enters as a square root, and the V-cycle count in
/// `multilevel_hypergraph_bisect` takes the same square root, so raising the
/// budget splits between more restarts and more refinement of each rather than
/// multiplying into either.
fn num_hg_restarts(n: usize, effort_scale: f64) -> usize {
    let base = if n >= 400 {
        6
    } else if n >= 100 {
        4
    } else {
        2
    };
    (((base as f64) * effort_scale.sqrt()).round() as usize).max(1)
}

impl MultilevelTarget for Hypergraph {
    type Scratch = FmScratch;

    fn num_vertices(&self) -> usize {
        self.vertex_count
    }

    fn coarsen_one(&self, rng: &mut Xorshift64, part: Option<&[u8]>) -> Option<(Self, Vec<u32>)> {
        coarsen_one_level(self, MIN_COARSEN_SIZE, rng, part).map(|level| (level.hg, level.mapping))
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
        u64::from(hyperedge_cut(self, part))
    }
}

/// Multilevel 2-way bisection of a hypergraph: the best hyperedge cut over
/// several restarts. The result contains both sides when there are at least
/// two vertices.
///
/// `config.max_imbalance` bounds each side at
/// `ceil((0.5 + max_imbalance) * num_vertices)`. `config.seed` selects the RNG
/// streams; nothing here reads a clock of its own. `config.effort` scales
/// restart and V-cycle counts, with `1.0` as the baseline.
///
/// A caller that sets [`crate::stop_flag`] gets the best restart that had
/// already finished, or the index split — the first half of the vertices
/// against the second — where none had.
///
/// # Errors
///
/// Returns an error when the imbalance or effort is outside its documented
/// range.
pub fn multilevel_hypergraph_bisect(
    hg: &Hypergraph,
    config: HypergraphBisectionConfig,
) -> Result<Bisection, Error> {
    validate_max_imbalance(config.max_imbalance, "hypergraph-bisection")?;
    if !config.effort.is_finite() || config.effort <= 0.0 || config.effort > MAX_EFFORT {
        return Err(Error::InvalidInput(format!(
            "hypergraph-bisection effort must be greater than 0.0 and at most {MAX_EFFORT}, got {}",
            config.effort,
        )));
    }
    let num_vertices = hg.vertex_count;
    if let Some(part) = tiny_bisection(num_vertices) {
        return Ok(Bisection::new(part));
    }

    if hg.num_hyperedges() == 0 {
        return Ok(Bisection::new(index_split(num_vertices)));
    }

    let mut best_part = Vec::new();
    // Wider than the cut it holds; see the same value in `initial`.
    let mut best_cut = u64::MAX;

    // Best-of-N on the cut, the objective the caller asked for here; see "Where
    // the two bisectors differ" in the shared partition bookkeeping.
    let restarts = num_hg_restarts(num_vertices, config.effort);
    let num_vcycles = (max_vcycles(num_vertices) as f64 * config.effort.sqrt()).round() as usize;
    let mut scratch = FmScratch::new();
    let mut stop = BisectionStop::new(None);
    for restart in 0..restarts {
        let mut rng = bisector_stream(restart_seed(config.seed, restart));
        // A restart stopped before its first pass finishes is half-refined, so
        // it comes back as `None` and is dropped; one stopped during a V-cycle
        // keeps its last completed pass.
        let Some(part) = multilevel_bisect_once(
            hg,
            num_vcycles,
            &mut rng,
            config.max_imbalance,
            &mut scratch,
            &mut stop,
        ) else {
            break;
        };
        let candidate_cut = u64::from(hyperedge_cut(hg, &part));
        if candidate_cut < best_cut {
            best_cut = candidate_cut;
            best_part = part;
        }
        if stop.stopped() {
            break;
        }
    }

    if best_part.is_empty() {
        best_part = index_split(num_vertices);
    }
    Ok(Bisection::new(best_part))
}
