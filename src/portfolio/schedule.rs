//! Derives per-phase elimination deadlines from the residual classification and
//! generates the indexed sampling and hedge schedule and stage budgets.
//!
//! Hides seed and band arithmetic, lazy hedge weight cells, and stage-budget
//! projection behind [`Classified`], [`Schedule`], [`StageBudget`], and
//! [`extra_sample`].

use std::cell::OnceCell;
use std::time::{Duration, Instant};

use crate::Graph;
use crate::adjacency::Adjacency;
use crate::deadline::{expired, remaining};
use crate::elimination::Order;
use crate::elimination::engine::EngineOrder;
use crate::elimination::execution::ElimStop;
use crate::embedding::{self, Embedding};

use super::config::{self, DIVERSE_PASS_RESERVE, FLOWCUTTER_RESERVE, PortfolioConfig};
use super::flowcutter_tail::admitted_flowcutter_reserve;
use super::residual::Residual;
use super::trace::{CandidateOutcome, Pass, Stage};
use super::{InitialOrderBuilder, reads_weights};

/// Interleave stride for sampled relative-fill inside ordinary restarts on
/// non-bipartite graphs: restarts `0..7` stay on min-fill and every eighth
/// (`ordinary_index % 8 == 7`) samples relative fill.
pub(super) const RELATIVE_FILL_RESTART_STRIDE: u64 = 8;

/// Sampled relative-fill draws run before the diverse pass and closing pooled
/// stages on non-bipartite graphs so a relative-fill tree enters the pool under
/// [`Stage::RelativeFill`] even when the restart loop stops before reaching the
/// interleaved restarts.
pub(super) const RELATIVE_FILL_PRE_RECOMBINE_DRAWS: u64 = 1;

const SAMPLE_SEED_OFFSET: u64 = 100;
const SAMPLE_SEED_STRIDE: u64 = 7919;
/// Separates a random hedge weighting from the run's other draws.
const HEDGE_RANDOM_SEED_OFFSET: u64 = 6151;
/// Separates one random hedge weighting from the next.
const HEDGE_RANDOM_SEED_STRIDE: u64 = 104_729;

/// Nanoseconds [`writeout_reserve`] keeps per residual vertex for each thousand
/// vertices the residual holds.
///
/// Bagging the residual and picking the winner out of the candidates grow
/// with the residual, because the residual goes into one bag and every bag
/// beside it is then tested against that one. Measured across 121 graphs of
/// 10,000 vertices and up, stopped part-way through min-degree and then handed
/// over, it came to 1.0 second at 105,000 vertices, 1.6 at 152,000, 2.7 at
/// 200,000 and 3.3 at 237,000: a little under 15 microseconds a vertex, which
/// is what this keeps.
const WRITEOUT_NANOS_PER_RESIDUAL_VERTEX: u64 = 15_000;

/// Nanoseconds [`writeout_reserve`] keeps per vertex and per edge of the whole
/// graph, for building the decomposition and writing it out. Its bags hold
/// every vertex once plus the fill the order added, and both are serialised a
/// vertex at a time: measured at under 30 ns per bag vertex, with the widest
/// run writing 4 million of them in 127 ms. Three hundred leaves room for a
/// caller that has to get the graph in and the decomposition out around the
/// run, which on a graph of 17 million edges took another 1.2 seconds.
const WRITEOUT_NANOS_PER_ELEMENT: u64 = 300;

/// Floor under [`writeout_reserve`]. Below about 3,000 vertices the terms above
/// come to less than the granularity the elimination stops at.
pub(super) const MIN_WRITEOUT_RESERVE: Duration = Duration::from_millis(50);

/// Ceiling on [`writeout_reserve`]. The handover does not keep growing with the
/// graph: over every corpus graph above 300,000 vertices, up to 2.4 million, it
/// stayed between 0.2 and 3.9 seconds with no trend in size, because what it
/// costs follows how many bags the elimination built rather than how many
/// vertices it started with. Without a ceiling the terms above would price a
/// graph of a million vertices out of the second stage altogether. Four seconds
/// covers the widest handover measured and still leaves the elimination a share
/// of the stage on any graph.
pub(super) const MAX_WRITEOUT_RESERVE: Duration = Duration::from_millis(4_000);

/// The residual's class and the three deadlines that follow from it:
/// [`restart_deadline`], [`initial_candidate_deadline`] and
/// [`initial_search_cutoff`].
#[derive(Clone, Copy)]
pub(super) struct Classified {
    pub(super) residual: Residual,
    /// Where the restart phase stops.
    pub(super) restart_deadline: Option<Instant>,
    /// Where the initial loop stops starting another candidate.
    pub(super) initial_deadline: Option<Instant>,
    /// Where an initial candidate's own search ends.
    pub(super) initial_cutoff: Option<Instant>,
}

impl Classified {
    /// `writeout` is what the elimination keeps back at the end of the hard
    /// window to hand its answer over, set where the trailing FlowCutter
    /// candidate has declined the second stage.
    ///
    /// `tail_budget` is the budget the trailing FlowCutter slot is configured
    /// with, and `None` where there is no such slot.
    pub(super) fn new(
        residual: Residual,
        writeout: Option<Duration>,
        tail_budget: Option<Duration>,
        soft_deadline: Option<Instant>,
        hard_deadline: Option<Instant>,
    ) -> Self {
        let restart_deadline = restart_deadline(
            residual,
            soft_deadline,
            hard_deadline,
            writeout,
            tail_budget,
        );
        Self {
            residual,
            restart_deadline,
            initial_deadline: initial_candidate_deadline(residual, soft_deadline, restart_deadline),
            initial_cutoff: initial_search_cutoff(residual, soft_deadline, restart_deadline),
        }
    }
}

pub(super) fn sample_seed(base_seed: u64, sample_index: u64) -> u64 {
    base_seed.wrapping_add(SAMPLE_SEED_OFFSET + sample_index.wrapping_mul(SAMPLE_SEED_STRIDE))
}

/// The seed the `stream`-th random hedge weighting is drawn from:
/// `base_seed + 6151 + stream * 104729`. The offset is not a multiple of the
/// ordinary sampling stride, so no weighting lands on a restart's seed, and the
/// weights come off a stream of their own inside
/// [`random_weights`](crate::embedding::random_weights), so the elimination
/// draws are untouched.
pub(super) fn hedge_random_seed(base_seed: u64, stream: u64) -> u64 {
    base_seed
        .wrapping_add(HEDGE_RANDOM_SEED_OFFSET)
        .wrapping_add(stream.wrapping_mul(HEDGE_RANDOM_SEED_STRIDE))
}

/// The sampling weights one weighted stage runs on. They are derived the first
/// time a candidate of that stage asks for them, which is after the plain
/// diverse pass, so a run that never reaches the stage never pays for them.
#[derive(Clone, Copy)]
pub(super) enum ModifiedWeights<'a> {
    /// The vertices placed and ranked by eccentricity, most peripheral first.
    Ranked {
        cell: &'a OnceCell<Vec<u32>>,
        graph: &'a Graph,
        /// The graph's adjacency, built by whichever stage places first and
        /// read by the rest: every stage builds the same one.
        adjacency: &'a OnceCell<Adjacency>,
        dim: usize,
        rounds: usize,
        seed: u64,
        deadline: Option<Instant>,
    },
    /// Uniform weights from `seed`, drawn on first use into `cell`.
    Random {
        cell: &'a OnceCell<Vec<u32>>,
        count: usize,
        seed: u64,
    },
}

impl<'a> ModifiedWeights<'a> {
    fn get(self) -> &'a [u32] {
        match self {
            ModifiedWeights::Ranked {
                cell,
                graph,
                adjacency,
                dim,
                rounds,
                seed,
                deadline,
            } => cell.get_or_init(|| {
                Embedding::compute_on(
                    adjacency.get_or_init(|| Adjacency::of(graph)),
                    dim,
                    seed,
                    rounds,
                    embedding::DEFAULT_PATIENCE,
                    embedding::DEFAULT_TOLERANCE,
                    &mut || expired(deadline),
                )
                .rank_weights(true)
            }),
            ModifiedWeights::Random { cell, count, seed } => {
                cell.get_or_init(|| embedding::random_weights(count, seed))
            }
        }
    }
}

/// How wide a tie set the ordinary restarts draw from, and whether every
/// second restart drops back to the exact minimum.
#[derive(Clone, Copy, Default)]
pub(super) struct SampleBand {
    /// How far above the minimum fill the tie set reaches, in fill edges.
    pub(super) width: u64,
    /// Alternate between the exact minimum and `width`, restart by restart.
    pub(super) alternate: bool,
}

impl SampleBand {
    /// The band the `index`-th ordinary restart draws from. Alternating, the
    /// even restarts draw from the exact minimum, which is the candidate a
    /// portfolio without a band runs at that seed, and the odd ones from the
    /// band; so the restarts keep both draws instead of trading one for the
    /// other.
    pub(super) fn at(self, index: u64) -> u64 {
        if self.alternate && index.is_multiple_of(2) {
            0
        } else {
            self.width
        }
    }
}

/// Everything the sampling phase draws a candidate from. The phase asks for
/// index 0, 1, 2, … and stops at the first `None`.
#[derive(Clone, Copy)]
pub(super) struct Schedule<'a> {
    pub(super) base_seed: u64,
    /// The ordinary restarts run sampled min-degree in place of sampled
    /// min-fill.
    pub(super) min_degree_restarts: bool,
    /// Interleave sampled relative-fill into ordinary restarts on top-level
    /// non-bipartite graphs.
    pub(super) relative_fill_restarts: bool,
    /// Ordinary restarts on offer: the configured count, or `u64::MAX` where
    /// the restart deadline ends them instead of the count.
    pub(super) ordinary_runs: u64,
    /// Diverse candidates in one pass.
    pub(super) diverse_runs: u64,
    /// One entry per weighted stage, in the order the stages run. Empty when
    /// nothing is hedged.
    pub(super) modified: &'a [ModifiedWeights<'a>],
    /// How many fixed orders each weighted stage repeats, zero when nothing
    /// repeats them.
    pub(super) fixed_runs: u64,
    /// Builds the fixed orders, for the repeats.
    pub(super) initial_orders: InitialOrderBuilder,
    /// The sampling weights every plain candidate draws with: the caller's.
    pub(super) weights: &'a [u32],
    /// The band the ordinary restarts draw their tie set from.
    pub(super) band: SampleBand,
}

impl<'a> Schedule<'a> {
    /// Whether the portfolio's own candidates run against modified ones.
    fn hedged(self) -> bool {
        !self.modified.is_empty()
    }

    /// How many weighted stages run, one per weighting. Zero when nothing is
    /// hedged.
    pub(super) fn modified_stages(self) -> u64 {
        self.modified.len() as u64
    }

    /// The weights of the `stage`-th weighted stage.
    fn modified_weights(self, stage: u64) -> &'a [u32] {
        self.modified
            .get(stage as usize)
            .expect("a modified candidate runs only under a hedge that has its stage")
            .get()
    }

    /// Candidates in one weighted stage: the fixed orders that read the
    /// weights, then the diverse pass again.
    pub(super) fn stage_length(self) -> u64 {
        self.fixed_runs.saturating_add(self.diverse_runs)
    }

    /// Where the ordinary restarts start in the sample sequence. A residual
    /// whose restarts fall back to min-degree runs no pass before them.
    pub(super) fn ordinary_start(self) -> u64 {
        if self.min_degree_restarts {
            0
        } else {
            self.passes_total()
        }
    }

    /// Candidates before the ordinary restarts: the plain diverse pass, then
    /// one weighted stage per weighting.
    pub(super) fn passes_total(self) -> u64 {
        self.diverse_runs
            .saturating_add(self.stage_length().saturating_mul(self.modified_stages()))
    }

    /// Candidates the sampling phase has to offer: whatever runs before the
    /// ordinary restarts, and the restarts themselves.
    pub(super) fn total(self) -> u64 {
        self.ordinary_start().saturating_add(self.ordinary_runs)
    }

    /// Which pass a candidate belongs to, `stage` counting the weighted stages
    /// from zero.
    fn pass(self, plain: bool, stage: u64) -> Pass {
        match (self.hedged(), plain) {
            (false, _) => Pass::Only,
            (true, true) => Pass::Plain,
            (true, false) => Pass::Modified { index: stage as u8 },
        }
    }

    /// The `index`-th fixed order that reads weights, on the `stage`-th
    /// weighted stage's weights.
    fn weighted_fixed(self, index: u64, stage: u64) -> Option<(Order<'a>, u64)> {
        (self.initial_orders)(self.base_seed, self.modified_weights(stage))
            .into_iter()
            .filter(|candidate| reads_weights(candidate.order))
            .nth(index as usize)
            .map(|candidate| (candidate.order, candidate.seed))
    }

    /// The `index`-th candidate of one diverse pass, on the caller's weights
    /// when `plain` and on the `stage`-th weighted stage's otherwise.
    fn diverse_sample(self, index: u64, plain: bool, stage: u64) -> Sample<'a> {
        let (degree_coefficient, seed_index) = Self::diverse_candidate(index);
        let weights = if plain {
            self.weights
        } else {
            self.modified_weights(stage)
        };
        sample_at(
            Order::FillDegreeSampled {
                weights,
                degree_coefficient,
            },
            sample_seed(self.base_seed, seed_index),
            self.pass(plain, stage),
            EliminationPhase::ExtraSampling,
        )
    }

    /// The coefficient and seed index of the `index`-th candidate of one
    /// diverse pass.
    fn diverse_candidate(index: u64) -> (i8, u64) {
        let initial_runs = config::DIVERSE_INITIAL_COEFFICIENTS.len() as u64;
        if index < initial_runs {
            return (config::DIVERSE_INITIAL_COEFFICIENTS[index as usize], 0);
        }
        let replay_index = index - initial_runs;
        let replay_runs = config::DIVERSE_REPLAY_COEFFICIENTS.len() as u64;
        (
            config::DIVERSE_REPLAY_COEFFICIENTS[(replay_index % replay_runs) as usize],
            1 + replay_index / replay_runs,
        )
    }
}

/// How much of the budget the hedge's weighted stages may spend, and how much
/// of it they have spent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct StageBudget {
    /// What the plain pass cost: preprocessing, the fixed orders and the plain
    /// diverse pass.
    plain: Duration,
    /// What the stages may spend between them. Unbounded without a soft budget,
    /// where nothing is being taken from anything.
    allowance: Duration,
    /// What the stages that have run cost between them.
    spent: Duration,
    /// What the last stage that ran cost.
    last: Option<Duration>,
}

impl StageBudget {
    /// The stages' share of the budget, decided once the plain pass has both
    /// cost `plain` and left `left` of the time the restart phase has.
    pub(super) fn new(plain: Duration, left: Option<Duration>, reserve: f64) -> Self {
        Self {
            plain,
            allowance: left.map_or(Duration::MAX, |left| left.mul_f64(reserve)),
            spent: Duration::ZERO,
            last: None,
        }
    }

    /// What one more stage is projected to cost.
    pub(super) fn projected(&self) -> Duration {
        match self.last {
            Some(last) => last.min(self.plain),
            None => self.plain,
        }
    }

    /// Whether one more stage fits in what is left of the stages' share.
    pub(super) fn fits(&self) -> bool {
        self.last.is_none() || self.spent.saturating_add(self.projected()) <= self.allowance
    }

    /// Record a stage that ran and cost `cost`.
    pub(super) fn charge(&mut self, cost: Duration) {
        self.spent = self.spent.saturating_add(cost);
        self.last = Some(cost);
    }

    /// What the rule refused a stage on.
    pub(super) fn refusal(&self) -> CandidateOutcome {
        CandidateOutcome::StageSkipped {
            projected: self.projected(),
            spent: self.spent,
            allowance: self.allowance,
        }
    }
}

/// One candidate of the sampling phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Sample<'a> {
    pub(super) order: EngineOrder<'a>,
    pub(super) seed: u64,
    pub(super) pass: Pass,
    pub(super) stage: Stage,
    /// Which bag-pool slot receives this candidate's tree. Matches
    /// `stage.slot()` except for interleaved relative-fill restarts, which
    /// trace as [`Stage::Sample`] and pool under [`Stage::RelativeFill`].
    pub(super) pool_slot: u32,
    /// How far above the minimum score this candidate's tie set reaches. Only
    /// the ordinary restarts ever carry a band.
    pub(super) band: u64,
}

/// One sample, labelled as `phase` labels its order.
fn sample_at(order: Order<'_>, seed: u64, pass: Pass, phase: EliminationPhase) -> Sample<'_> {
    let stage = stage_of(order, phase);
    Sample {
        order: order.into(),
        seed,
        pass,
        stage,
        pool_slot: stage.slot(),
        band: 0,
    }
}

pub(super) fn extra_sample(schedule: Schedule<'_>, index: u64) -> Option<Sample<'_>> {
    let base_seed = schedule.base_seed;
    if schedule.min_degree_restarts {
        // These runs are the whole sampling phase: a residual that falls back
        // to min-degree runs neither the diverse pass nor a weighted stage, so
        // there is nothing here for a hedge to run against.
        if index >= schedule.ordinary_runs {
            return None;
        }
        return Some(sample_at(
            Order::MinDegreeSampled {
                weights: schedule.weights,
            },
            sample_seed(base_seed, index),
            Pass::Only,
            EliminationPhase::ExtraSampling,
        ));
    }

    debug_assert!(schedule.diverse_runs <= config::MAX_DIVERSE_SAMPLING_RUNS);
    // The first diverse pass is the one a portfolio without the hedge runs:
    // the caller's weights and the same seeds.
    if index < schedule.diverse_runs {
        return Some(schedule.diverse_sample(index, true, 0));
    }
    let stage_length = schedule.stage_length();
    if schedule.hedged() && stage_length > 0 {
        // Then one weighted stage per weighting, in the series' order: the
        // fixed orders that read the weights, on that stage's ranking this
        // time, and then the diverse pass again on it.
        let after_plain = index - schedule.diverse_runs;
        if after_plain < stage_length.saturating_mul(schedule.modified_stages()) {
            let stage_index = after_plain / stage_length;
            let within = after_plain % stage_length;
            if within < schedule.fixed_runs {
                let (order, seed) = schedule.weighted_fixed(within, stage_index)?;
                return Some(sample_at(
                    order,
                    seed,
                    schedule.pass(false, stage_index),
                    EliminationPhase::Initial,
                ));
            }
            return Some(schedule.diverse_sample(within - schedule.fixed_runs, false, stage_index));
        }
    }

    let ordinary_index = index - schedule.ordinary_start();
    if ordinary_index >= schedule.ordinary_runs {
        return None;
    }
    let pass = schedule.pass(true, 0);
    let seed = sample_seed(base_seed, ordinary_index);
    if schedule.relative_fill_restarts
        && ordinary_index % RELATIVE_FILL_RESTART_STRIDE == RELATIVE_FILL_RESTART_STRIDE - 1
    {
        let relative_index = ordinary_index / RELATIVE_FILL_RESTART_STRIDE;
        // Relative-fill keys are in 1/16 fill-per-degree units, so alternating
        // 0 and `band.width` mixes exact quantized relative-fill (strict
        // simpliciality, no dilution on high-degree graphs) with a narrow
        // fractional band that breaks singleton ties on sparse graphs.
        let band = if relative_index.is_multiple_of(2) {
            0
        } else {
            schedule.band.width
        };
        return Some(Sample {
            order: EngineOrder::RelativeFillSampled {
                weights: schedule.weights,
            },
            seed,
            pass,
            stage: Stage::Sample,
            pool_slot: Stage::RelativeFill.slot(),
            band,
        });
    }
    // Nothing is given up here: the restarts are the whole sequence a
    // portfolio without the hedge runs, seed for seed.
    let mut restart = sample_at(
        Order::MinFillSampled {
            weights: schedule.weights,
        },
        seed,
        pass,
        EliminationPhase::ExtraSampling,
    );
    restart.band = schedule.band.at(ordinary_index);
    Some(restart)
}

/// The label for `order` in `phase`. A sampled min-fill order is a restart in
/// the sampling phase and the portfolio's own min-fill candidate before it.
pub(super) fn stage_of(order: Order<'_>, phase: EliminationPhase) -> Stage {
    match (order, phase) {
        (Order::NestedDissection, _) => Stage::NestedDissection,
        (Order::MinDegree | Order::MinDegreeSampled { .. }, _) => Stage::MinDegree,
        (
            Order::MinFill | Order::MinFillRanked { .. } | Order::MinFillSampled { .. },
            EliminationPhase::Initial | EliminationPhase::AdmittedInitial(_),
        ) => Stage::MinFill,
        (
            Order::MinFill | Order::MinFillRanked { .. } | Order::MinFillSampled { .. },
            EliminationPhase::ExtraSampling,
        ) => Stage::Sample,
        (
            Order::FillDegreeSampled {
                degree_coefficient, ..
            },
            _,
        ) => Stage::Diverse { degree_coefficient },
        (Order::MinimalTriangulation, _) => Stage::MinimalTriangulation,
        (Order::MaximumCardinality, _) => Stage::MaximumCardinality,
        (Order::RelativeFill, _) => Stage::RelativeFill,
        (Order::Ranked { .. } | Order::MinFillWeighted { .. }, _) => {
            unreachable!("the portfolio runs no caller-ranked order")
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum EliminationPhase {
    Initial,
    /// An expensive initial order on a residual the caller's raised limit
    /// admitted, carrying the instant it runs to.
    AdmittedInitial(Option<Instant>),
    ExtraSampling,
}

/// Where the elimination phases stop.
pub(super) fn restart_deadline(
    residual: Residual,
    soft_deadline: Option<Instant>,
    hard_deadline: Option<Instant>,
    writeout: Option<Duration>,
    tail_budget: Option<Duration>,
) -> Option<Instant> {
    let (Some(soft), Some(hard)) = (soft_deadline, hard_deadline) else {
        return soft_deadline;
    };
    let reserve = match (residual, writeout) {
        // The trailing candidate runs at this size, so its reserve stands
        // whatever the handover would cost.
        (Residual::Ordinary, _) => FLOWCUTTER_RESERVE,
        // A second stage FlowCutter declined belongs to the elimination, and
        // all it has to keep back there is the handover.
        (_, Some(writeout)) => writeout,
        // The admitted restarts run into the hard window, up to whatever the
        // trailing candidate can use of it.
        (Residual::Admitted, None) => {
            admitted_flowcutter_reserve(hard.saturating_duration_since(soft), tail_budget)
        }
        // Past the caller's limit the second stage stays with FlowCutter.
        (Residual::Large, None) => return Some(soft),
    };
    match hard.checked_sub(reserve) {
        Some(reserved) if reserved > soft => Some(reserved),
        _ => Some(soft),
    }
}

/// What a run keeps at the end of the hard window to hand its answer over.
pub(super) fn writeout_reserve(graph: &Graph, residual: usize) -> Duration {
    let completion = (residual as u64).saturating_mul(WRITEOUT_NANOS_PER_RESIDUAL_VERTEX);
    let elements = u64::from(graph.num_vertices).saturating_add(graph.edges.len() as u64);
    let writeout = elements.saturating_mul(WRITEOUT_NANOS_PER_ELEMENT);
    Duration::from_nanos(completion.saturating_add(writeout))
        .clamp(MIN_WRITEOUT_RESERVE, MAX_WRITEOUT_RESERVE)
}

/// The cutoff an expensive order on an admitted residual runs to: half the time
/// the restarts' own deadline has left when the order starts.
pub(super) fn admitted_cutoff(
    restart_deadline: Option<Instant>,
    hard_deadline: Option<Instant>,
) -> Option<Instant> {
    let Some(restart) = restart_deadline else {
        return hard_deadline;
    };
    Some(crate::meter::now() + remaining(restart) / 2)
}

/// The deadline the initial loop reads between candidates: once it has passed,
/// whatever has already returned is the answer.
pub(super) fn initial_candidate_deadline(
    residual: Residual,
    soft_deadline: Option<Instant>,
    restart_deadline: Option<Instant>,
) -> Option<Instant> {
    match residual {
        Residual::Ordinary => soft_deadline,
        Residual::Admitted | Residual::Large => restart_deadline,
    }
}

/// Where an initial candidate's own search ends, which [`elimination_stop`]
/// hands the core as its soft cutoff.
pub(super) fn initial_search_cutoff(
    residual: Residual,
    soft_deadline: Option<Instant>,
    restart_deadline: Option<Instant>,
) -> Option<Instant> {
    match residual {
        Residual::Ordinary | Residual::Admitted => soft_deadline,
        Residual::Large => restart_deadline,
    }
}

/// Whether another restart is admitted: one projected to cost `projected` and
/// started at `now` has to end before every deadline it must respect.
pub(super) fn restart_admitted(
    now: Instant,
    projected: Duration,
    deadlines: [Option<Instant>; 2],
) -> bool {
    let Some(finish) = now.checked_add(projected) else {
        return false;
    };
    deadlines
        .iter()
        .flatten()
        .all(|deadline| finish <= *deadline)
}

/// Whether the diverse pass runs, given what the initial orders cost.
pub(super) fn diverse_pass_fits(
    plain: Duration,
    orders: u32,
    restart_deadline: Option<Instant>,
) -> bool {
    let Some(deadline) = restart_deadline else {
        return true;
    };
    plain / orders.max(1) <= remaining(deadline).mul_f64(DIVERSE_PASS_RESERVE)
}

/// How many restart seeds the schedule draws.
pub(super) fn restart_count(config: PortfolioConfig, restart_deadline: Option<Instant>) -> u64 {
    if config.restarts_to_deadline && restart_deadline.is_some() {
        u64::MAX
    } else {
        config.sampling_runs
    }
}

/// Initial candidates may use the complete two-stage window so the first one
/// can always return a decomposition. Extra samples stop at the restart
/// deadline; the rest of the hard window belongs to FlowCutter.
pub(super) fn elimination_stop(
    phase: EliminationPhase,
    cutoff: Option<Instant>,
    hard_deadline: Option<Instant>,
    width_bound: Option<u32>,
) -> ElimStop {
    ElimStop {
        soft_deadline: cutoff,
        hard_deadline: match phase {
            EliminationPhase::Initial => hard_deadline,
            EliminationPhase::AdmittedInitial(own) => own,
            EliminationPhase::ExtraSampling => cutoff,
        },
        width_bound,
    }
}
