//! Run several decomposition constructions and keep the candidates they
//! produce.
//!
//! The candidates themselves come from the elimination engine; the single-order
//! construction in [`crate::elimination::decompose`] does not go through
//! here.

use std::cell::OnceCell;
use std::time::{Duration, Instant};

mod bipartite_lift;
mod candidates;
mod closing;
mod config;
mod flowcutter_tail;
mod residual;
mod schedule;
mod trace;

#[cfg(test)]
mod tests;

use crate::adjacency::Adjacency;
use crate::deadline::{expired, remaining};
use crate::decomposition;
use crate::elimination::Order;
use crate::elimination::engine::{self, EngineOrder};
use crate::{Error, Graph, TreeDecomposition};

pub use candidates::Candidate;
use candidates::{CandidateSet, ScheduleStop};
use closing::{ClosingWindows, reinsert_at_end, run_closing_stages};
pub use config::{
    DEFAULT_HEDGE_DIMS, Hedge, HedgeSeries, HedgeWeights, MAX_DIVERSE_SAMPLING_RUNS,
    MAX_HEDGE_PASSES, PortfolioConfig, SamplingPatience,
};
use flowcutter_tail::flowcutter_declines_second_stage;
use residual::{Residual, is_min_degree_variant, is_min_fill_variant, min_fill_estimate};
use schedule::{
    Classified, EliminationPhase, ModifiedWeights, RELATIVE_FILL_PRE_RECOMBINE_DRAWS, SampleBand,
    Schedule, StageBudget, admitted_cutoff, diverse_pass_fits, elimination_stop, extra_sample,
    hedge_random_seed, restart_admitted, restart_count, sample_seed, stage_of, writeout_reserve,
};
pub use trace::{CandidateOrigin, CandidateOutcome, CandidateTrace, Pass, Shape, Stage};

pub(crate) const SECOND_CANDIDATE_SEED_OFFSET: u64 = 42;

/// One candidate before the restart phase. Every one of them runs on the
/// preprocessed residual the portfolio builds once.
#[derive(Clone, Copy)]
struct InitialCandidate<'a> {
    order: Order<'a>,
    seed: u64,
    update_order_ties: bool,
}

/// Builds a run's candidate list for a seed, given the weight vector.
type InitialOrderBuilder = for<'w> fn(u64, &'w [u32]) -> Vec<InitialCandidate<'w>>;

#[derive(Clone, Copy)]
enum CandidateRetention {
    All,
    BestOnly,
}

/// What a run keeps of its candidates, and what it reports about them.
#[derive(Clone, Copy)]
struct Collection {
    retention: CandidateRetention,
    /// Whether a produced candidate carries its shape numbers. Only a run with
    /// a trace sink has anywhere to report them, and they cost a pass over the
    /// bags, so an untraced run does not compute them.
    traced: bool,
    /// Whether the standard portfolio runs final vertex reinsertion and holds
    /// back its share of the hard window. Sub-runs such as the bipartite lift
    /// and [`sampled_min_fill_candidates`] leave it off.
    reinserts_after: bool,
    /// Whether sampled relative-fill may run on non-bipartite graphs.
    /// Enabled for every top-level portfolio call (including when
    /// `bipartite_lift` is disabled) and turned off only for the recursive
    /// projected sub-portfolios inside [`bipartite_lift::run`].
    allow_relative_fill_sampling: bool,
}

impl Collection {
    fn all(traced: bool) -> Self {
        Collection {
            retention: CandidateRetention::All,
            traced,
            reinserts_after: false,
            allow_relative_fill_sampling: true,
        }
    }

    fn best_only(traced: bool) -> Self {
        Collection {
            retention: CandidateRetention::BestOnly,
            traced,
            reinserts_after: false,
            allow_relative_fill_sampling: true,
        }
    }

    fn reinserting(self) -> Self {
        Collection {
            reinserts_after: true,
            ..self
        }
    }

    fn without_relative_fill_sampling(self) -> Self {
        Collection {
            allow_relative_fill_sampling: false,
            ..self
        }
    }
}

/// The caller's trace callback paired with the instant the portfolio run began,
/// so every stage reports elapsed time from the same start.
struct TraceSink<'a> {
    started: Instant,
    sink: &'a mut dyn FnMut(CandidateTrace),
}

impl TraceSink<'_> {
    fn report(&mut self, origin: CandidateOrigin, outcome: CandidateOutcome) {
        self.report_at(crate::meter::now(), origin, outcome);
    }

    fn report_at(&mut self, now: Instant, origin: CandidateOrigin, outcome: CandidateOutcome) {
        (self.sink)(CandidateTrace {
            stage: origin.stage,
            seed: origin.seed,
            pass: origin.pass,
            outcome,
            elapsed: now.saturating_duration_since(self.started),
        });
    }
}

/// The standard portfolio's fixed candidates. Vertex-order min-degree runs
/// first so it supplies a deterministic incumbent before the sampled orders.
fn standard_orders(base_seed: u64, weights: &[u32]) -> Vec<InitialCandidate<'_>> {
    let second_seed = base_seed.wrapping_add(SECOND_CANDIDATE_SEED_OFFSET);
    vec![
        InitialCandidate {
            order: Order::MinDegree,
            seed: base_seed,
            update_order_ties: true,
        },
        InitialCandidate {
            order: Order::MinDegreeSampled { weights },
            seed: base_seed,
            update_order_ties: false,
        },
        InitialCandidate {
            order: Order::NestedDissection,
            seed: base_seed,
            update_order_ties: false,
        },
        InitialCandidate {
            order: Order::MinFillSampled { weights },
            seed: base_seed,
            update_order_ties: false,
        },
        InitialCandidate {
            order: Order::MinDegreeSampled { weights },
            seed: second_seed,
            update_order_ties: false,
        },
        InitialCandidate {
            order: Order::NestedDissection,
            seed: second_seed,
            update_order_ties: false,
        },
    ]
}

/// Whether `order` draws its ties from the sampling weights, and so runs a
/// second time under a hedge.
fn reads_weights(order: Order<'_>) -> bool {
    order.tie_weights().is_some()
}

/// The fixed candidate at the front of the sampled-min-fill portfolio.
fn sampled_min_fill_orders(base_seed: u64, weights: &[u32]) -> Vec<InitialCandidate<'_>> {
    vec![InitialCandidate {
        order: Order::MinFillSampled { weights },
        seed: base_seed,
        update_order_ties: false,
    }]
}

struct PreparedPortfolio {
    seed: u64,
    config: PortfolioConfig,
    allow_relative_fill_sampling: bool,
    started: Instant,
    started_units: u64,
    soft_deadline: Option<Instant>,
    closing: ClosingWindows,
    prebuilt: engine::Prebuilt,
    candidates: CandidateSet,
}

fn prepare_portfolio_run(
    graph: &Graph,
    seed: u64,
    config: PortfolioConfig,
    collection: Collection,
    initial_count: usize,
) -> Result<PreparedPortfolio, Error> {
    config::validate(config)?;
    let started = crate::meter::now();
    // Where the run stands on the work clock, so estimates written in work
    // units can be read at the rate this machine is actually running them.
    let started_units = crate::meter::units_spent();
    let deadlines =
        crate::deadline::staged(started, config.soft_budget, config.hard_budget, "portfolio")?;
    let prebuilt = engine::prebuild(graph, deadlines.soft);
    let closing = ClosingWindows::carve(
        graph,
        &prebuilt,
        started,
        config,
        collection,
        deadlines.soft,
        deadlines.hard,
    );
    let mut candidates = match collection.retention {
        CandidateRetention::All => CandidateSet::all(initial_count + 1),
        CandidateRetention::BestOnly => CandidateSet::best_only(),
    }
    .reporting_shape(collection.traced)
    .with_deadline(deadlines.hard);
    if closing.recombine || closing.local_merge {
        candidates = candidates.collecting_bags(decomposition::BagPoolLimits::standard());
    }
    Ok(PreparedPortfolio {
        seed,
        config,
        allow_relative_fill_sampling: collection.allow_relative_fill_sampling,
        started,
        started_units,
        soft_deadline: deadlines.soft,
        closing,
        prebuilt,
        candidates,
    })
}

/// Run a portfolio: bipartite lift, initial orders, sampling phase, closing
/// stages, and optional final vertex reinsertion.
///
/// At least one candidate always carries a decomposition: the first is exempt
/// from both between-candidate skips, runs with no `width_bound` (so it cannot
/// abort on width) and with deadline completion enabled (so a deadline stop
/// still yields a decomposition).
fn run_portfolio(
    graph: &Graph,
    weights: &[u32],
    seed: u64,
    initial_orders: InitialOrderBuilder,
    config: PortfolioConfig,
    collection: Collection,
    trace: &mut dyn FnMut(CandidateTrace),
) -> Result<CandidateSet, Error> {
    let orders = initial_orders(seed, weights);
    let mut prepared = prepare_portfolio_run(graph, seed, config, collection, orders.len())?;
    let mut trace = TraceSink {
        started: prepared.started,
        sink: trace,
    };
    let is_bipartite = match bipartite_lift::run(
        graph,
        weights,
        seed,
        initial_orders,
        config,
        &mut prepared.candidates,
        &mut trace,
    )? {
        Some(bipartite) => bipartite,
        None if prepared.allow_relative_fill_sampling => bipartite_lift::is_bipartite(graph),
        None => false,
    };
    let initial = run_initial_orders(graph, &orders, &mut prepared, &mut trace);
    run_sampling_phase(
        graph,
        weights,
        initial_orders,
        &initial,
        is_bipartite,
        &mut prepared,
        &mut trace,
    );
    run_closing_stages(graph, weights, &initial, &mut prepared, &mut trace)?;
    if config.vertex_reinsertion && collection.reinserts_after {
        reinsert_at_end(
            graph,
            Some(&prepared.prebuilt),
            seed,
            config,
            &mut prepared.candidates,
            &mut trace,
        );
    }
    Ok(prepared.candidates)
}

struct InitialOrdersResult {
    classified: Classified,
    hard_deadline_tripped: bool,
    min_fill_finished: bool,
    fill_pass_cost: Option<Duration>,
    initial_runs: u32,
}

fn settle_classification(
    current: Option<Classified>,
    first_order: Order<'_>,
    cost: Duration,
    soft_deadline: Option<Instant>,
) -> Option<Residual> {
    let min_fill = min_fill_estimate(first_order, cost);
    match current.map(|class| class.residual) {
        None => Some(Residual::from_measurement(min_fill, soft_deadline)),
        Some(Residual::Large) => Some(Residual::paced_above_the_limit(min_fill, soft_deadline)),
        Some(_) => None,
    }
}

fn hard_deadline_tripped_after(
    stop: ScheduleStop,
    outcome: CandidateOutcome,
    phase: EliminationPhase,
    hard_deadline: Option<Instant>,
) -> bool {
    // An expensive order on an admitted residual runs to a cutoff of its own,
    // and the engine reports reaching that the same way it reports the
    // portfolio's hard deadline. Reaching it says nothing about how much of
    // the portfolio's budget is left, so read the clock instead of stopping.
    let own_cutoff = matches!(phase, EliminationPhase::AdmittedInitial(_));
    match (stop, outcome) {
        (ScheduleStop::HardDeadline, _) if !own_cutoff => true,
        (_, CandidateOutcome::Produced { .. } | CandidateOutcome::DeadlineReached) => {
            expired(hard_deadline)
        }
        (
            _,
            CandidateOutcome::WidthAborted
            | CandidateOutcome::StageSkipped { .. }
            | CandidateOutcome::NotStarted
            | CandidateOutcome::SamplingStopped { .. }
            | CandidateOutcome::TailBounded { .. },
        ) => false,
    }
}

fn run_initial_orders(
    graph: &Graph,
    initial_orders: &[InitialCandidate],
    prepared: &mut PreparedPortfolio,
    trace: &mut TraceSink<'_>,
) -> InitialOrdersResult {
    let config = prepared.config;
    let soft_deadline = prepared.soft_deadline;
    let hard_deadline = prepared.closing.hard_deadline;
    let active = prepared.prebuilt.num_active();
    let by_size = Residual::from_size(active, config.expensive_orders_up_to);
    let writeout = (by_size != Some(Residual::Ordinary)
        && flowcutter_declines_second_stage(graph, config, soft_deadline, hard_deadline))
    .then(|| writeout_reserve(graph, active));
    let tail_budget = config.flowcutter_budget;
    let mut classified: Option<Classified> = by_size.map(|residual| {
        Classified::new(
            residual,
            writeout,
            tail_budget,
            soft_deadline,
            hard_deadline,
        )
    });
    let mut hard_deadline_tripped = false;
    let mut min_fill_finished = false;
    let mut fill_pass_cost = None;
    let mut initial_runs: u32 = 0;

    for (i, candidate) in initial_orders.iter().copied().enumerate() {
        let order = candidate.order;
        let residual = classified.map(|class| class.residual);
        let initial_deadline = classified.map_or(soft_deadline, |class| class.initial_deadline);
        let initial_cutoff = classified.map_or(soft_deadline, |class| class.initial_cutoff);
        // Honour the deadline between orders (when set), but always run
        // order 0 so we return something even on huge graphs.
        if i > 0 && expired(initial_deadline) {
            break;
        }
        let expensive = !is_min_degree_variant(order);
        if i > 0 && residual == Some(Residual::Large) && expensive {
            continue;
        }
        if residual == Some(Residual::Admitted) && matches!(order, Order::NestedDissection) {
            trace.report(
                CandidateOrigin {
                    stage: Stage::NestedDissection,
                    seed: candidate.seed,
                    pass: Pass::Only,
                },
                CandidateOutcome::NotStarted,
            );
            continue;
        }
        let phase = match classified {
            Some(class) if class.residual == Residual::Admitted && expensive => {
                EliminationPhase::AdmittedInitial(admitted_cutoff(
                    class.restart_deadline,
                    hard_deadline,
                ))
            }
            _ => EliminationPhase::Initial,
        };
        let complete_on_deadline =
            prepared.candidates.is_empty() || residual != Some(Residual::Ordinary);
        let candidate_started = crate::meter::now();
        let run = engine::run_order_prebuilt(
            &mut prepared.prebuilt,
            engine::RunSpec {
                order: order.into(),
                seed: candidate.seed,
                sample_band: 0,
                update_order_ties: candidate.update_order_ties,
                stop: elimination_stop(
                    phase,
                    initial_cutoff,
                    hard_deadline,
                    prepared.candidates.best_width(),
                ),
                complete_on_deadline,
                setup_deadline: match phase {
                    EliminationPhase::AdmittedInitial(cutoff) => cutoff,
                    _ => None,
                },
            },
        );
        let origin = CandidateOrigin {
            stage: stage_of(order, phase),
            seed: candidate.seed,
            pass: Pass::Only,
        };
        let (outcome, stop) = prepared.candidates.record_elimination(run, origin);
        initial_runs += 1;
        let cost = crate::meter::now().saturating_duration_since(candidate_started);
        if initial_runs == 1
            && let Some(settled) = settle_classification(classified, order, cost, soft_deadline)
        {
            classified = Some(Classified::new(
                settled,
                writeout,
                tail_budget,
                soft_deadline,
                hard_deadline,
            ));
        }
        if is_min_fill_variant(order)
            && stop == ScheduleStop::Continue
            && matches!(outcome, CandidateOutcome::Produced { .. })
        {
            min_fill_finished = true;
            fill_pass_cost.get_or_insert(cost);
        }
        trace.report(origin, outcome);
        hard_deadline_tripped = hard_deadline_tripped_after(stop, outcome, phase, hard_deadline);
        if hard_deadline_tripped {
            break;
        }
    }
    InitialOrdersResult {
        classified: classified.expect("the sizes or the first candidate decide the class"),
        hard_deadline_tripped,
        min_fill_finished,
        fill_pass_cost,
        initial_runs,
    }
}

fn build_modified_weights<'a>(
    graph: &'a Graph,
    seed: u64,
    config: PortfolioConfig,
    residual: Residual,
    restart_deadline: Option<Instant>,
    cells: &'a [OnceCell<Vec<u32>>],
    placement_adjacency: &'a OnceCell<Adjacency>,
) -> Vec<ModifiedWeights<'a>> {
    match config.hedge.series() {
        Some(series) if residual == Residual::Ordinary => series
            .weights()
            .iter()
            .zip(cells)
            .map(|(entry, cell)| match *entry {
                HedgeWeights::Eccentricity { dim, rounds } => ModifiedWeights::Ranked {
                    cell,
                    graph,
                    adjacency: placement_adjacency,
                    dim,
                    rounds,
                    seed,
                    deadline: restart_deadline,
                },
                HedgeWeights::Random { stream } => ModifiedWeights::Random {
                    cell,
                    count: graph.num_vertices() as usize,
                    seed: hedge_random_seed(seed, stream),
                },
            })
            .collect(),
        _ => Vec::new(),
    }
}

struct StageBudgetState {
    started: Instant,
    non_plain_cost: Duration,
    reserve: f64,
    restart_deadline: Option<Instant>,
    budget: Option<StageBudget>,
    stage_started: Duration,
}

impl StageBudgetState {
    /// Admit the `stage_index`-th weighted stage, charging the prior one and
    /// reporting `StageSkipped` for every remaining stage when it does not fit.
    fn enter_stage(
        &mut self,
        stage_index: u64,
        stage_count: u64,
        seed: u64,
        trace: &mut TraceSink<'_>,
    ) -> bool {
        let now = crate::meter::now();
        let elapsed = now.saturating_duration_since(self.started);
        let budget = self.budget.get_or_insert_with(|| {
            StageBudget::new(
                elapsed.saturating_sub(self.non_plain_cost),
                self.restart_deadline.map(remaining),
                self.reserve,
            )
        });
        if stage_index > 0 {
            budget.charge(elapsed.saturating_sub(self.stage_started));
        }
        if !budget.fits() {
            let outcome = budget.refusal();
            for skipped in stage_index..stage_count {
                trace.report_at(
                    now,
                    CandidateOrigin {
                        stage: Stage::WeightedStage,
                        seed,
                        pass: Pass::Modified {
                            index: skipped as u8,
                        },
                    },
                    outcome,
                );
            }
            return false;
        }
        self.stage_started = elapsed;
        true
    }
}

fn run_sampling_phase(
    graph: &Graph,
    weights: &[u32],
    order_builder: InitialOrderBuilder,
    initial: &InitialOrdersResult,
    is_bipartite: bool,
    prepared: &mut PreparedPortfolio,
    trace: &mut TraceSink<'_>,
) {
    let seed = prepared.seed;
    let config = prepared.config;
    let started = prepared.started;
    let hard_deadline = prepared.closing.hard_deadline;
    let residual = initial.classified.residual;
    let restart_deadline = initial.classified.restart_deadline;
    let cells: [OnceCell<Vec<u32>>; MAX_HEDGE_PASSES] = std::array::from_fn(|_| OnceCell::new());
    let placement_adjacency: OnceCell<Adjacency> = OnceCell::new();
    let modified = build_modified_weights(
        graph,
        seed,
        config,
        residual,
        restart_deadline,
        &cells,
        &placement_adjacency,
    );
    let fixed_runs = if !modified.is_empty() {
        order_builder(seed, weights)
            .iter()
            .filter(|candidate| reads_weights(candidate.order))
            .count() as u64
    } else {
        0
    };
    let cardinality_search_cost =
        run_cardinality_searches(initial.hard_deadline_tripped, prepared, trace);
    let ordinary_runs = restart_count(config, restart_deadline);
    let diverse_samples = if residual == Residual::Ordinary
        && diverse_pass_fits(
            crate::meter::now().saturating_duration_since(started),
            initial.initial_runs,
            restart_deadline,
        ) {
        config.diverse_sampling_runs
    } else {
        0
    };
    let min_degree_restarts = match residual {
        Residual::Ordinary => false,
        Residual::Admitted => !initial.min_fill_finished,
        Residual::Large => true,
    };
    // On a bipartite graph every neighbourhood is an independent set, so
    // `fill(u) / deg(u)` reduces to min-degree. Gate sampled relative-fill on
    // top-level non-bipartite graphs so bipartite inputs and bipartite-lift
    // sub-portfolios keep all ordinary restarts on min-fill.
    let relative_fill_enabled = prepared.allow_relative_fill_sampling && !is_bipartite;
    let relative_fill_cost = if relative_fill_enabled
        && !min_degree_restarts
        && !initial.hard_deadline_tripped
        && prepared.prebuilt.num_active() > 0
        && (diverse_samples > 0 || prepared.closing.recombine || prepared.closing.local_merge)
    {
        run_relative_fill_samples(
            weights,
            !modified.is_empty(),
            restart_deadline,
            hard_deadline,
            prepared,
            trace,
        )
    } else {
        Duration::ZERO
    };
    let schedule = Schedule {
        base_seed: seed,
        min_degree_restarts,
        relative_fill_restarts: relative_fill_enabled,
        ordinary_runs,
        diverse_runs: diverse_samples,
        modified: &modified,
        fixed_runs,
        initial_orders: order_builder,
        weights,
        band: SampleBand {
            width: config.sample_band,
            alternate: config.sample_band_alternate,
        },
    };
    let total_samples = schedule.total();
    let stage_length = schedule.stage_length();
    let stages_start = schedule.diverse_runs;
    let stages_end = schedule.passes_total();
    let stage_count = schedule.modified_stages();
    let mut stage_budget = StageBudgetState {
        started,
        non_plain_cost: cardinality_search_cost.saturating_add(relative_fill_cost),
        reserve: config.hedge_reserve.0,
        restart_deadline,
        budget: None,
        stage_started: Duration::ZERO,
    };
    let mut sample_index: u64 = 0;
    let mut restart_finished = crate::meter::now();
    let mut previous_restart: Option<Duration> = None;
    let ordinary_start = schedule.ordinary_start();
    let mut last_improvement: Option<u64> = None;
    while sample_index < total_samples
        && !initial.hard_deadline_tripped
        && !expired(restart_deadline)
    {
        if sample_index >= ordinary_start {
            let restarts = sample_index - ordinary_start;
            if config
                .sampling_patience
                .stalled(restarts, last_improvement, schedule.ordinary_runs)
            {
                trace.report(
                    CandidateOrigin {
                        stage: Stage::SampledRestarts,
                        seed,
                        pass: Pass::Only,
                    },
                    CandidateOutcome::SamplingStopped {
                        restarts,
                        last_improvement,
                        left: restart_deadline.map(remaining),
                    },
                );
                break;
            }
        }
        if stage_length > 0
            && (stages_start..stages_end).contains(&sample_index)
            && (sample_index - stages_start).is_multiple_of(stage_length)
        {
            let stage_index = (sample_index - stages_start) / stage_length;
            if !stage_budget.enter_stage(stage_index, stage_count, seed, trace) {
                sample_index = stages_end;
                continue;
            }
        }
        if let Some(projected) = previous_restart
            && !restart_admitted(
                restart_finished,
                projected,
                [restart_deadline, hard_deadline],
            )
        {
            break;
        }
        let candidate = extra_sample(schedule, sample_index)
            .expect("sample index is below the configured total");
        let run = engine::run_order_prebuilt(
            &mut prepared.prebuilt,
            engine::RunSpec {
                order: candidate.order,
                seed: candidate.seed,
                sample_band: candidate.band,
                update_order_ties: false,
                stop: elimination_stop(
                    EliminationPhase::ExtraSampling,
                    restart_deadline,
                    hard_deadline,
                    prepared.candidates.best_width(),
                ),
                complete_on_deadline: false,
                setup_deadline: None,
            },
        );
        let origin = CandidateOrigin {
            stage: candidate.stage,
            seed: candidate.seed,
            pass: candidate.pass,
        };
        let (outcome, _) =
            prepared
                .candidates
                .record_elimination_in_slot(run, origin, candidate.pool_slot);
        let finished = crate::meter::now();
        previous_restart = Some(finished.saturating_duration_since(restart_finished));
        restart_finished = finished;
        if sample_index >= ordinary_start
            && matches!(outcome, CandidateOutcome::Produced { best: true, .. })
        {
            last_improvement = Some(sample_index - ordinary_start);
        }
        trace.report_at(finished, origin, outcome);
        match outcome {
            CandidateOutcome::DeadlineReached => break,
            CandidateOutcome::Produced { .. }
            | CandidateOutcome::WidthAborted
            | CandidateOutcome::NotStarted
            | CandidateOutcome::StageSkipped { .. }
            | CandidateOutcome::SamplingStopped { .. }
            | CandidateOutcome::TailBounded { .. } => {
                sample_index += 1;
            }
        }
    }
}

/// Sampled relative-fill draw run before the diverse pass so a relative-fill
/// tree enters the bag pool under [`Stage::RelativeFill`] before recombination
/// and local merge, and tightens the incumbent width bound ahead of the diverse
/// and hedged stages. Draw 0 uses the exact quantized minimum (band 0); any
/// further draws open to `config.sample_band`.
fn run_relative_fill_samples(
    weights: &[u32],
    hedged: bool,
    restart_deadline: Option<Instant>,
    hard_deadline: Option<Instant>,
    prepared: &mut PreparedPortfolio,
    trace: &mut TraceSink<'_>,
) -> Duration {
    let seed = prepared.seed;
    let config = prepared.config;
    let pass = if hedged { Pass::Plain } else { Pass::Only };
    let before = crate::meter::now();
    for draw_index in 0..RELATIVE_FILL_PRE_RECOMBINE_DRAWS {
        if expired(restart_deadline) {
            break;
        }
        let draw_seed = sample_seed(seed, draw_index);
        let band = if draw_index == 0 {
            0
        } else {
            config.sample_band
        };
        let run = engine::run_order_prebuilt(
            &mut prepared.prebuilt,
            engine::RunSpec {
                order: EngineOrder::RelativeFillSampled { weights },
                seed: draw_seed,
                sample_band: band,
                update_order_ties: false,
                stop: elimination_stop(
                    EliminationPhase::ExtraSampling,
                    restart_deadline,
                    hard_deadline,
                    prepared.candidates.best_width(),
                ),
                complete_on_deadline: false,
                setup_deadline: None,
            },
        );
        let origin = CandidateOrigin {
            stage: Stage::RelativeFill,
            seed: draw_seed,
            pass,
        };
        let (outcome, _) = prepared.candidates.record_elimination(run, origin);
        trace.report(origin, outcome);
        if matches!(outcome, CandidateOutcome::DeadlineReached) {
            break;
        }
    }
    crate::meter::now().saturating_duration_since(before)
}

/// The cardinality-search candidates between the fixed orders and the restarts:
/// first the plain maximum cardinality search, then MCS-M, which is the same
/// search with a longer reach. Both are deterministic, each runs only on a
/// residual its own gate admits, and both run against the soft deadline.
///
/// Returns what they cost, which the hedge's model of a stage leaves out.
fn run_cardinality_searches(
    hard_deadline_tripped: bool,
    prepared: &mut PreparedPortfolio,
    trace: &mut TraceSink<'_>,
) -> Duration {
    let seed = prepared.seed;
    let config = prepared.config;
    let soft_deadline = prepared.soft_deadline;
    let hard_deadline = prepared.closing.hard_deadline;
    let mut cardinality_search_cost = Duration::ZERO;
    for (gate, order) in [
        (config.maximum_cardinality, Order::MaximumCardinality),
        (config.minimal_triangulation, Order::MinimalTriangulation),
    ] {
        let Some(gate) = gate else { continue };
        if hard_deadline_tripped
            || prepared.prebuilt.num_active() > gate as usize
            || expired(soft_deadline)
        {
            continue;
        }
        let before = crate::meter::now();
        let run = engine::run_order_prebuilt(
            &mut prepared.prebuilt,
            engine::RunSpec {
                order: order.into(),
                seed,
                sample_band: 0,
                update_order_ties: false,
                stop: elimination_stop(
                    EliminationPhase::ExtraSampling,
                    soft_deadline,
                    hard_deadline,
                    prepared.candidates.best_width(),
                ),
                complete_on_deadline: false,
                setup_deadline: None,
            },
        );
        let origin = CandidateOrigin {
            stage: stage_of(order, EliminationPhase::ExtraSampling),
            seed,
            pass: Pass::Only,
        };
        let (outcome, _) = prepared.candidates.record_elimination(run, origin);
        let now = crate::meter::now();
        cardinality_search_cost += now.saturating_duration_since(before);
        trace.report_at(now, origin, outcome);
    }
    cardinality_search_cost
}

/// Run one sampled min-fill order, then up to
/// the configured number of further seeds, then an optional trailing
/// FlowCutter candidate — and return every decomposition produced, sorted as
/// [`candidates`] sorts. Never empty: the first candidate always produces one.
///
/// The caller picks among them, commonly by width and then total bag size.
///
/// # Errors
///
/// Returns an error for a weight count that differs from the graph vertex
/// count, an invalid deadline or FlowCutter budget, or an invalid FlowCutter
/// result.
pub fn sampled_min_fill_candidates(
    graph: &Graph,
    weights: &[u32],
    seed: u64,
    config: PortfolioConfig,
) -> Result<Vec<TreeDecomposition>, Error> {
    validate_weights(graph, weights)?;
    Ok(run_portfolio(
        graph,
        weights,
        seed,
        sampled_min_fill_orders,
        config,
        Collection::all(false),
        &mut |_| {},
    )?
    .into_decompositions())
}

fn standard_candidate_set(
    graph: &Graph,
    weights: &[u32],
    seed: u64,
    config: PortfolioConfig,
    collection: Collection,
    trace: &mut dyn FnMut(CandidateTrace),
) -> Result<CandidateSet, Error> {
    validate_weights(graph, weights)?;
    run_portfolio(
        graph,
        weights,
        seed,
        standard_orders,
        config,
        collection.reinserting(),
        trace,
    )
}

/// Run the standard portfolio and return every distinct decomposition it
/// produced. Bags contained in an adjacent bag are contracted in each, as
/// [`decompose`] contracts them in the one it returns, and the list is sorted
/// ascending by width and then total bag size of the contracted form, with
/// ties kept in candidate order (a stable sort), so the first is the
/// decomposition [`decompose`] returns. A decomposition that several
/// candidates produced, the same bags under the same tree, is listed once.
/// Never empty.
///
/// # Errors
///
/// Returns an error for a weight count that differs from the graph vertex
/// count, an invalid deadline or FlowCutter budget, or an invalid FlowCutter
/// result.
pub fn candidates(
    graph: &Graph,
    weights: &[u32],
    seed: u64,
    config: PortfolioConfig,
) -> Result<Vec<TreeDecomposition>, Error> {
    Ok(standard_candidate_set(
        graph,
        weights,
        seed,
        config,
        Collection::all(false),
        &mut |_| {},
    )?
    .into_decompositions())
}

/// [`candidates`], each with the candidate of the schedule that produced it,
/// reporting every candidate to `trace` as it finishes.
///
/// The list is what [`candidates`] returns, so its first entry is the
/// decomposition [`decompose`] returns; the origins say which stage, seed and
/// pass of the schedule each one came from, which is what a caller that ranks
/// the candidates itself needs to attribute its choice. A decomposition that
/// several candidates produced carries the origin of the first of them in
/// the list's order; `trace` still reports each of those candidates.
///
/// A traced run computes each produced candidate's bag mass and widest
/// separator, one pass over its bags. A caller that does not read the trace
/// should call [`candidates`], which skips that pass.
///
/// # Errors
///
/// Returns the same errors as [`candidates`].
pub fn candidates_traced(
    graph: &Graph,
    weights: &[u32],
    seed: u64,
    config: PortfolioConfig,
    trace: &mut dyn FnMut(CandidateTrace),
) -> Result<Vec<Candidate>, Error> {
    Ok(
        standard_candidate_set(graph, weights, seed, config, Collection::all(true), trace)?
            .into_candidates(),
    )
}

/// Return the standard portfolio's best candidate by width, then total bag
/// size. Bags contained in an adjacent bag are contracted before return.
///
/// # Errors
///
/// Returns the same configuration and weight errors as [`candidates`].
pub fn decompose(
    graph: &Graph,
    weights: &[u32],
    seed: u64,
    config: PortfolioConfig,
) -> Result<TreeDecomposition, Error> {
    best_candidate(graph, weights, seed, config, false, &mut |_| {})
}

/// [`decompose`] for a caller with only a graph, a seed and an optional
/// budget: [`PortfolioConfig::standalone`] at that budget, and equal weights,
/// which is what a caller with no ranking of the vertices supplies.
///
/// # Errors
///
/// Returns the same configuration errors as [`decompose`].
pub fn decompose_standard(
    graph: &Graph,
    seed: u64,
    budget: Option<Duration>,
) -> Result<TreeDecomposition, Error> {
    let weights = vec![1; graph.num_vertices() as usize];
    decompose(graph, &weights, seed, PortfolioConfig::standalone(budget))
}

/// [`decompose`], reporting every candidate to `trace` as it finishes.
///
/// The portfolio returns one decomposition and says nothing about where it
/// came from; this says. The candidate the portfolio returns is the last one
/// reported as [`CandidateOutcome::Produced`] with `best` set.
///
/// A traced run computes the bag mass and widest separator of each
/// candidate that is not wider than the incumbent, one pass over its bags.
/// A caller that does not read the trace should call [`decompose`], which
/// skips that pass.
///
/// # Errors
///
/// Returns the same configuration and weight errors as [`candidates`].
pub fn decompose_traced(
    graph: &Graph,
    weights: &[u32],
    seed: u64,
    config: PortfolioConfig,
    trace: &mut dyn FnMut(CandidateTrace),
) -> Result<TreeDecomposition, Error> {
    best_candidate(graph, weights, seed, config, true, trace)
}

/// [`decompose`] and [`decompose_traced`], with `traced` saying whether the
/// candidates carry their shape numbers.
fn best_candidate(
    graph: &Graph,
    weights: &[u32],
    seed: u64,
    config: PortfolioConfig,
    traced: bool,
    trace: &mut dyn FnMut(CandidateTrace),
) -> Result<TreeDecomposition, Error> {
    Ok(standard_candidate_set(
        graph,
        weights,
        seed,
        config,
        Collection::best_only(traced),
        trace,
    )?
    .into_decompositions()
    .into_iter()
    .next()
    .expect("first candidate always produces a decomposition"))
}

/// The standard portfolio's winner, refined by FlowCutter cuts
/// ([`refine_with_flowcutter`](crate::decomposition::refine_with_flowcutter)).
///
/// `refinement_budget` bounds the refinement pass. Both halves are anytime:
/// the portfolio keeps the best decomposition found so far, and a skipped
/// refinement returns it unchanged.
///
/// # Errors
///
/// Returns the same errors as [`decompose`] and
/// [`refine_with_flowcutter`](crate::decomposition::refine_with_flowcutter).
pub fn decompose_and_refine(
    graph: &Graph,
    weights: &[u32],
    seed: u64,
    config: PortfolioConfig,
    refinement_budget: Option<Duration>,
) -> Result<TreeDecomposition, Error> {
    let td = decompose(graph, weights, seed, config)?;
    decomposition::refine_with_flowcutter(td, graph, refinement_budget)
}

fn validate_weights(graph: &Graph, weights: &[u32]) -> Result<(), Error> {
    if weights.len() != graph.num_vertices as usize {
        return Err(Error::InvalidInput(format!(
            "portfolio has {} weights for {} vertices",
            weights.len(),
            graph.num_vertices
        )));
    }
    Ok(())
}
