use std::cell::OnceCell;
use std::time::{Duration, Instant};

mod residual;

use super::candidates::{CandidateSet, ScheduleStop};
use super::config::{
    FLOWCUTTER_RESERVE, MAX_DIVERSE_SAMPLING_RUNS, MIN_FLOWCUTTER_CANDIDATE_MS, validate,
};
use super::flowcutter_tail::Spent;
use super::residual::Residual;
use super::schedule::{
    EliminationPhase, ModifiedWeights, Sample, SampleBand, Schedule, StageBudget, elimination_stop,
    extra_sample, hedge_random_seed, restart_admitted, restart_deadline, sample_seed,
};
use super::trace::CandidateOrigin;
use super::{
    CandidateOutcome, DEFAULT_HEDGE_DIMS, Hedge, HedgeSeries, HedgeWeights, Pass, PortfolioConfig,
    SamplingPatience, Stage,
};
use crate::adjacency::Adjacency;
use crate::elimination::Order;
use crate::elimination::engine::EngineOrder;
use crate::elimination::engine::OrderRun;
use crate::elimination::execution::Cutoff;
use crate::tests::td_fixture::grid;
use crate::{Graph, TreeDecomposition};

/// An unhedged schedule: the caller's weights on every candidate, one diverse
/// pass, no weighted stage to run against it, and non-bipartite relative-fill
/// interleaving enabled.
fn schedule(base_seed: u64, min_degree_restarts: bool, weights: &[u32]) -> Schedule<'_> {
    Schedule {
        base_seed,
        min_degree_restarts,
        relative_fill_restarts: true,
        ordinary_runs: 1_000,
        diverse_runs: 46,
        modified: &[],
        fixed_runs: 0,
        initial_orders: super::standard_orders,
        weights,
        band: SampleBand::default(),
    }
}

/// A weighted stage whose ranking is already in `cell`, so the candidates can
/// be read without placing one.
fn placed<'a>(
    graph: &'a Graph,
    cell: &'a OnceCell<Vec<u32>>,
    adjacency: &'a OnceCell<Adjacency>,
    ranking: &[u32],
) -> ModifiedWeights<'a> {
    cell.set(ranking.to_vec()).expect("the cell is empty");
    ModifiedWeights::Ranked {
        cell,
        graph,
        adjacency,
        dim: 3,
        rounds: 1_000,
        seed: 0,
        deadline: None,
    }
}

/// A hedged schedule that runs `modified`, one weighted stage per entry.
fn hedged<'a>(
    base_seed: u64,
    modified: &'a [ModifiedWeights<'a>],
    weights: &'a [u32],
    fixed_runs: u64,
) -> Schedule<'a> {
    Schedule {
        modified,
        fixed_runs,
        ..schedule(base_seed, false, weights)
    }
}

/// Any origin will do for a set fed by hand.
const ORIGIN: CandidateOrigin = CandidateOrigin {
    stage: Stage::MinFill,
    seed: 0,
    pass: Pass::Only,
};

fn three_vertex_candidates() -> (
    Graph,
    TreeDecomposition,
    TreeDecomposition,
    TreeDecomposition,
) {
    let graph = Graph::new(3, []);
    let wide = TreeDecomposition::new(&graph, [vec![0, 1, 2]], []).unwrap();
    let narrow =
        TreeDecomposition::new(&graph, [vec![0], vec![1], vec![2]], [(0, 1), (1, 2)]).unwrap();
    let medium = TreeDecomposition::new(&graph, [vec![0, 1], vec![1, 2]], [(0, 1)]).unwrap();
    (graph, wide, narrow, medium)
}

#[test]
fn best_only_candidate_storage_discards_losing_decompositions() {
    let (_, wide, narrow, medium) = three_vertex_candidates();
    let mut candidates = CandidateSet::best_only();

    candidates.push(wide, ORIGIN);
    candidates.push(narrow, ORIGIN);
    candidates.push(medium, ORIGIN);

    let retained = candidates.into_decompositions();
    assert_eq!(retained.len(), 1);
    assert_eq!(retained[0].treewidth(), 0);
}

/// A candidate that completes its residual at the hard cutoff is the winner
/// where nothing came before it, and the trace has to say so: `decompose_traced`
/// promises the returned decomposition is the last one reported as `Produced`
/// with `best` set, and the command line reads exactly that to name the winner.
#[test]
fn a_candidate_that_completed_at_the_hard_cutoff_is_reported_as_produced() {
    let (_, _, only, _) = three_vertex_candidates();
    let mut candidates = CandidateSet::best_only();

    let (outcome, stop) =
        candidates.record_elimination(OrderRun::CompletedAtDeadline(Cutoff::Hard, only), ORIGIN);

    assert!(matches!(
        outcome,
        CandidateOutcome::Produced { best: true, .. }
    ));
    assert_eq!(stop, ScheduleStop::HardDeadline);
    assert_eq!(candidates.into_decompositions().len(), 1);
}

/// The bound handed to later elimination candidates is the narrowest width any
/// candidate produced, whatever came after it.
#[test]
fn the_incumbent_width_stays_with_the_narrowest_candidate() {
    let (_, wide, narrow, medium) = three_vertex_candidates();

    for mut candidates in [CandidateSet::all(3), CandidateSet::best_only()] {
        assert_eq!(candidates.best_width(), None);
        candidates.push(wide.clone(), ORIGIN);
        assert_eq!(candidates.best_width(), Some(2));
        candidates.push(narrow.clone(), ORIGIN);
        assert_eq!(candidates.best_width(), Some(0));
        candidates.push(medium.clone(), ORIGIN);
        assert_eq!(candidates.best_width(), Some(0));
    }
}

#[test]
fn best_only_candidate_storage_compares_compacted_bag_size() {
    let graph = Graph::new(3, []);
    let smaller_before_compaction =
        TreeDecomposition::new(&graph, [vec![0, 1], vec![1, 2]], [(0, 1)]).unwrap();
    let smaller_after_compaction = TreeDecomposition::new(
        &graph,
        [vec![0, 1], vec![0], vec![0], vec![2]],
        [(0, 1), (1, 2)],
    )
    .unwrap();
    let mut candidates = CandidateSet::best_only();

    candidates.push(smaller_before_compaction, ORIGIN);
    candidates.push(smaller_after_compaction, ORIGIN);

    let retained = candidates.into_decompositions();
    assert_eq!(retained.len(), 1);
    assert_eq!(retained[0].quality_key(), (1, 3));
}

#[test]
fn a_budgeted_portfolio_asks_for_the_same_schedule_at_every_budget() {
    // The whole schedule is offered on any budget; what a short one can
    // afford is decided against the clock when the run gets there.
    for milliseconds in [1, 300, 1_000, 4_749, 4_750, 30_000] {
        let budget = Duration::from_millis(milliseconds);
        let config = PortfolioConfig::standard_with_budget(budget);

        assert_eq!(config.soft_budget, Some(budget));
        assert_eq!(config.sampling_runs, 100);
        assert_eq!(config.diverse_sampling_runs, MAX_DIVERSE_SAMPLING_RUNS);
        assert_eq!(config.diverse_sampling_runs, 46);
        // The trailing slot holds the least a FlowCutter candidate runs in
        // even where the budget is shorter, so a short budget is not refused
        // for it; the window the run leaves it is what the tail declines.
        assert_eq!(
            config.flowcutter_budget,
            Some(budget.max(Duration::from_millis(MIN_FLOWCUTTER_CANDIDATE_MS)))
        );
        assert!(validate(config).is_ok());
        assert!(config.restarts_to_deadline);
    }
}

#[test]
fn the_restart_count_is_out_of_the_way_under_a_budget() {
    // A budgeted run stops its restarts at the restart deadline, so the count
    // it carries never decides anything and the schedule does not need a
    // second one for longer budgets.
    let deadline = crate::meter::now() + secs(1);
    let budgeted = PortfolioConfig::standard_with_budget(Duration::from_millis(4_750));

    assert_eq!(
        super::schedule::restart_count(budgeted, Some(deadline)),
        u64::MAX
    );
    assert_eq!(
        super::schedule::restart_count(budgeted.with_restarts_to_deadline(false), Some(deadline)),
        100,
        "capped, the count stops them",
    );
    assert_eq!(
        super::schedule::restart_count(PortfolioConfig::standard(), None),
        100,
        "with no deadline to run to, the count is all there is",
    );
}

#[test]
fn the_diverse_pass_is_admitted_at_the_evaluation_budget_whatever_the_orders_cost() {
    // A 4,750 ms soft budget takes its hard deadline at 9,500 ms, and on an
    // ordinary residual the restarts stop 1.5 s before that, so the restart
    // deadline is 8,000 ms into the run. The six initial orders end at the
    // soft deadline at the latest, and the pass is admitted anywhere in that
    // range.
    let admitted = |spent: u64, restart_window: u64| {
        super::schedule::diverse_pass_fits(
            Duration::from_millis(spent),
            6,
            Some(crate::meter::now() + Duration::from_millis(restart_window - spent)),
        )
    };
    for spent in (0..=4_750).step_by(50) {
        assert!(
            admitted(spent, 8_000),
            "the initial orders costing {spent} ms of the restarts' 8,000 leaves room for the pass",
        );
    }

    // Past the soft deadline the rule bites: initial orders that ran 7 s into
    // an 8-second restart window project a candidate the last second cannot
    // hold.
    assert!(!admitted(7_000, 8_000));

    // The same holds at every soft budget from about 2.25 s up, where a
    // default hard deadline puts the restart deadline far enough past the soft
    // one. Below that a run whose initial orders take the whole soft budget has
    // too little left to start the pass, which is the answer either way.
    assert!(admitted(2_500, 3_500), "a 2.5 s soft budget");
    assert!(admitted(30_000, 58_500), "a 30 s soft budget");
    assert!(!admitted(2_000, 2_500), "a 2 s soft budget");

    // No restart deadline, so the pass takes its time from nothing.
    assert!(super::schedule::diverse_pass_fits(secs(600), 6, None));
}

#[test]
fn only_the_budgeted_standard_portfolio_runs_its_restarts_to_the_deadline() {
    assert!(!PortfolioConfig::standard().restarts_to_deadline);
    assert!(!PortfolioConfig::sampled_min_fill().restarts_to_deadline);
    assert!(
        PortfolioConfig::standard()
            .with_restarts_to_deadline(true)
            .restarts_to_deadline
    );
    assert!(
        !PortfolioConfig::standard_with_budget(Duration::from_millis(4_750))
            .with_restarts_to_deadline(false)
            .restarts_to_deadline
    );
}

#[test]
fn the_standard_portfolio_starts_with_update_order_minimum_degree() {
    let weights = [1; 3];
    let candidates = super::standard_orders(0, &weights);

    assert_eq!(candidates.len(), 6);
    let candidate = candidates[0];
    assert_eq!(candidate.order, Order::MinDegree);
    assert!(candidate.update_order_ties);
    assert!(
        candidates[1..]
            .iter()
            .all(|candidate| !candidate.update_order_ties)
    );
}

#[test]
fn diverse_orders_can_be_taken_without_the_flowcutter_slot() {
    let budget = Duration::from_millis(4_750);
    let config = PortfolioConfig::standard()
        .with_soft_budget(budget)
        .with_sampling_runs(1_000)
        .with_diverse_sampling_runs(MAX_DIVERSE_SAMPLING_RUNS);

    assert_eq!(config.sampling_runs, 1_000);
    assert_eq!(config.diverse_sampling_runs, MAX_DIVERSE_SAMPLING_RUNS);
    assert_eq!(config.flowcutter_budget, None);
    assert!(validate(config).is_ok());
}

#[test]
fn more_diverse_orders_than_the_sampler_has_is_rejected() {
    let config =
        PortfolioConfig::standard().with_diverse_sampling_runs(MAX_DIVERSE_SAMPLING_RUNS + 1);

    let message = validate(config).unwrap_err().to_string();
    assert!(
        message.contains("diverse sampling runs"),
        "unexpected message: {message}"
    );
}

#[test]
fn an_explicit_hard_budget_does_not_change_the_soft_schedule() {
    let soft = Duration::from_millis(4_750);
    let hard = Duration::from_millis(9_000);
    let config = PortfolioConfig::standard_with_budget(soft).with_hard_budget(hard);

    assert_eq!(config.soft_budget, Some(soft));
    assert_eq!(config.hard_budget, Some(hard));
    assert_eq!(config.sampling_runs, 100);
    assert_eq!(config.diverse_sampling_runs, 46);
    assert_eq!(config.flowcutter_budget, Some(soft));
}

#[test]
fn every_standard_portfolio_hedges_by_default() {
    let stage = |dim| HedgeWeights::Eccentricity { dim, rounds: 1_000 };
    let hedge = Hedge::Passes(
        HedgeSeries::of(stage(3))
            .then(stage(1))
            .then(stage(2))
            .then(stage(4))
            .then(stage(8))
            .then(stage(5))
            .then(stage(6))
            .then(stage(7)),
    );

    assert_eq!(DEFAULT_HEDGE_DIMS, [3, 1, 2, 4, 8, 5, 6, 7]);
    assert_eq!(Hedge::eccentricity(), hedge);
    assert_eq!(
        Hedge::Passes(HedgeSeries::eccentricity_dims(&DEFAULT_HEDGE_DIMS)),
        hedge,
        "the default hedge is one eccentricity stage per default dimension"
    );
    assert_eq!(PortfolioConfig::standard().hedge, hedge);
    assert_eq!(
        PortfolioConfig::standard_with_budget(Duration::from_millis(4_750)).hedge,
        hedge
    );
    assert_eq!(
        PortfolioConfig::standard_with_budget(Duration::from_millis(500)).hedge,
        hedge
    );
    assert_eq!(PortfolioConfig::sampled_min_fill().hedge, Hedge::Off);
    assert_eq!(
        PortfolioConfig::standard().with_hedge(Hedge::Off).hedge,
        Hedge::Off,
        "a caller can turn it off"
    );
}

#[test]
fn a_hedge_placement_that_could_never_run_is_rejected() {
    let placement = |dim, rounds| {
        PortfolioConfig::standard().with_hedge(Hedge::Passes(HedgeSeries::of(
            HedgeWeights::Eccentricity { dim, rounds },
        )))
    };

    assert!(validate(placement(0, 8)).is_err());
    assert!(validate(placement(9, 8)).is_err());
    assert!(validate(placement(2, 0)).is_err());
    assert!(validate(PortfolioConfig::standard()).is_ok());
}

#[test]
fn a_hedge_series_is_checked_before_it_runs() {
    let graph = Graph::new(3, [(0, 1), (1, 2)]);
    let weights = [1; 3];
    let refuse = |series: HedgeSeries, expected: &str| {
        let error = super::decompose(
            &graph,
            &weights,
            0,
            PortfolioConfig::standard().with_hedge(Hedge::Passes(series)),
        )
        .expect_err("the configuration is not usable");
        let message = error.to_string();
        assert!(
            message.contains(expected),
            "{message:?} does not mention {expected:?}",
        );
    };

    refuse(
        HedgeSeries::eccentricity_dims(&[]),
        "at least one modified pass",
    );
    refuse(HedgeSeries::eccentricity_dims(&[2, 3, 2]), "twice");
    refuse(HedgeSeries::random(9), "at most 8 modified passes");
    refuse(HedgeSeries::eccentricity_dims(&[9]), "outside 1..=8");
    assert!(
        super::decompose(
            &graph,
            &weights,
            0,
            PortfolioConfig::standard()
                .with_hedge(Hedge::Passes(HedgeSeries::eccentricity_dims(&[1, 2, 3]))),
        )
        .is_ok(),
        "three dimensions is a usable series",
    );
}

#[test]
fn a_series_runs_one_stage_per_weighting_it_was_given() {
    assert_eq!(
        HedgeSeries::eccentricity_dims(&[1, 2]).len(),
        2,
        "one stage per dimension",
    );
    assert_eq!(HedgeSeries::random(3).len(), 3, "one stage per draw");
    assert_eq!(HedgeSeries::of(HedgeWeights::eccentricity()).len(), 1);
    assert!(HedgeSeries::random(0).is_empty());
}

#[test]
fn diverse_samples_precede_the_complete_ordinary_schedule() {
    let weights = [1; 3];
    let plan = schedule(0, false, &weights);
    let large = schedule(0, true, &weights);
    let expected_coefficients = [1, -1, -2, -3, -4, -5, -8, -7, -16, -32];

    for (index, expected) in expected_coefficients.into_iter().enumerate() {
        let sample = extra_sample(plan, index as u64).unwrap();
        let EngineOrder::Public(Order::FillDegreeSampled {
            degree_coefficient, ..
        }) = sample.order
        else {
            panic!("diverse sample {index} did not use a fill-degree order");
        };
        assert_eq!(degree_coefficient, expected);
        assert_eq!(sample.pass, Pass::Only, "nothing is hedged here");
    }
    assert!(matches!(
        extra_sample(plan, 46),
        Some(Sample {
            order: EngineOrder::Public(Order::MinFillSampled { .. }),
            ..
        })
    ));
    assert!(matches!(
        extra_sample(plan, 52),
        Some(Sample {
            order: EngineOrder::Public(Order::MinFillSampled { .. }),
            ..
        })
    ));
    assert!(matches!(
        extra_sample(plan, 53),
        Some(Sample {
            order: EngineOrder::RelativeFillSampled { .. },
            stage: Stage::Sample,
            ..
        })
    ));
    assert!(matches!(
        extra_sample(plan, 1_044),
        Some(Sample {
            order: EngineOrder::Public(Order::MinFillSampled { .. }),
            ..
        })
    ));
    assert!(matches!(
        extra_sample(plan, 1_045),
        Some(Sample {
            order: EngineOrder::RelativeFillSampled { .. },
            stage: Stage::Sample,
            ..
        })
    ));
    assert!(extra_sample(plan, 1_046).is_none());
    assert!(matches!(
        extra_sample(large, 999),
        Some(Sample {
            order: EngineOrder::Public(Order::MinDegreeSampled { .. }),
            ..
        })
    ));
    assert!(extra_sample(large, 1_000).is_none());
}

#[test]
fn diverse_samples_do_not_shift_the_ordinary_seed_stream() {
    let base_seed = 17;
    let weights = [1; 3];
    let plan = schedule(base_seed, false, &weights);
    let replay_coefficients = [-3, -5, -8, -16];

    for index in 0..10 {
        let sample = extra_sample(plan, index).unwrap();
        assert_eq!(sample.seed, sample_seed(base_seed, 0));
    }
    for replay_seed_index in 1u64..=9 {
        for (coefficient_index, expected_coefficient) in replay_coefficients.into_iter().enumerate()
        {
            let index = 10 + (replay_seed_index - 1) * 4 + coefficient_index as u64;
            let sample = extra_sample(plan, index).unwrap();
            let EngineOrder::Public(Order::FillDegreeSampled {
                degree_coefficient, ..
            }) = sample.order
            else {
                panic!("replayed diverse sample did not use a fill-degree order");
            };
            assert_eq!(degree_coefficient, expected_coefficient);
            assert_eq!(sample.seed, sample_seed(base_seed, replay_seed_index));
        }
    }

    assert_eq!(
        extra_sample(plan, 46).unwrap().seed,
        sample_seed(base_seed, 0)
    );
    assert_eq!(
        extra_sample(plan, 1_045).unwrap().seed,
        sample_seed(base_seed, 999)
    );
}

fn assert_plain_diverse_pass(plan: Schedule<'_>, unmodified: Schedule<'_>) {
    for index in 0..46 {
        let sample = extra_sample(plan, index).unwrap();
        let main = extra_sample(unmodified, index).unwrap();
        assert_eq!(sample.order, main.order, "diverse candidate {index}");
        assert_eq!(sample.seed, main.seed, "diverse candidate {index}");
        assert_eq!(sample.pass, Pass::Plain);
    }
}

fn assert_weighted_stage_schedule(
    plan: Schedule<'_>,
    unmodified: Schedule<'_>,
    base_seed: u64,
    stage: u64,
    weights: &[u32],
) {
    let stage_start = 46 + stage * (3 + 46);
    let fixed: Vec<(Order<'_>, u64)> = super::standard_orders(base_seed, weights)
        .into_iter()
        .filter(|candidate| super::reads_weights(candidate.order))
        .map(|candidate| (candidate.order, candidate.seed))
        .collect();
    assert_eq!(fixed.len(), 3, "nested dissection reads no weights");
    for (offset, &(order, seed)) in fixed.iter().enumerate() {
        let sample = extra_sample(plan, stage_start + offset as u64).unwrap();
        assert_eq!(
            sample.order,
            EngineOrder::Public(order),
            "stage {stage} fixed order {offset}"
        );
        assert_eq!(sample.seed, seed, "stage {stage} fixed order {offset}");
        assert_eq!(sample.pass, Pass::Modified { index: stage as u8 });
        assert!(
            matches!(sample.stage, Stage::MinDegree | Stage::MinFill),
            "fixed order {offset} is not a restart: {:?}",
            sample.stage,
        );
    }
    for index in 0..46 {
        let sample = extra_sample(plan, stage_start + 3 + index).unwrap();
        let main = extra_sample(unmodified, index).unwrap();
        let EngineOrder::Public(Order::FillDegreeSampled {
            degree_coefficient, ..
        }) = main.order
        else {
            panic!("diverse candidate {index} did not use a fill-degree order");
        };
        assert_eq!(
            sample.order,
            EngineOrder::Public(Order::FillDegreeSampled {
                weights,
                degree_coefficient,
            }),
            "stage {stage} diverse candidate {index}",
        );
        assert_eq!(sample.seed, main.seed, "stage {stage} candidate {index}");
        assert_eq!(sample.pass, Pass::Modified { index: stage as u8 });
    }
}

fn assert_unmodified_restarts(plan: Schedule<'_>, unmodified: Schedule<'_>, first_restart: u64) {
    for step in 0..1_000u64 {
        let sample = extra_sample(plan, first_restart + step).unwrap();
        let main = extra_sample(unmodified, 46 + step).unwrap();
        assert_eq!(sample.order, main.order, "restart {step}");
        assert_eq!(sample.seed, main.seed, "restart {step}");
        assert_eq!(sample.pass, Pass::Plain);
    }
    assert!(extra_sample(plan, first_restart + 1_000).is_none());
}

#[test]
fn the_hedge_leaves_every_restart_on_the_unmodified_sequence() {
    let graph = Graph::new(3, [(0, 1), (1, 2)]);
    let given = [1; 3];
    let ranked = vec![7, 1, 4];
    let base_seed = 17;
    let cell = OnceCell::new();
    let adjacency = OnceCell::new();
    let modified = [placed(&graph, &cell, &adjacency, &ranked)];
    let plan = hedged(base_seed, &modified, &given, 3);
    let unmodified = schedule(base_seed, false, &given);

    assert_plain_diverse_pass(plan, unmodified);
    assert_weighted_stage_schedule(plan, unmodified, base_seed, 0, &ranked);
    assert_unmodified_restarts(plan, unmodified, 46 + 3 + 46);
}

#[test]
fn an_alternating_band_leaves_every_second_restart_on_the_exact_minimum() {
    let given = [1; 4];
    let plan = Schedule {
        band: SampleBand {
            width: 2,
            alternate: true,
        },
        ..schedule(17, false, &given)
    };
    let plain = Schedule {
        band: SampleBand {
            width: 2,
            alternate: false,
        },
        ..schedule(17, false, &given)
    };
    let none = schedule(17, false, &given);

    // The plain diverse pass is 46 candidates; the restarts follow it.
    for index in 0..46 {
        assert_eq!(
            extra_sample(plan, index).unwrap().band,
            0,
            "candidate {index}"
        );
    }
    for restart in 0..16u64 {
        let index = 46 + restart;
        let sample = extra_sample(plan, index).unwrap();
        let is_relative = restart % 8 == 7;
        let expected_alt = if is_relative {
            if (restart / 8).is_multiple_of(2) {
                0
            } else {
                2
            }
        } else if restart.is_multiple_of(2) {
            0
        } else {
            2
        };
        let expected_plain = if is_relative && (restart / 8).is_multiple_of(2) {
            0
        } else {
            2
        };
        assert_eq!(sample.band, expected_alt, "restart {restart}");
        // Alternating changes the band a restart draws with, not its seed.
        assert_eq!(sample.seed, extra_sample(none, index).unwrap().seed);
        assert_eq!(sample.order, extra_sample(none, index).unwrap().order);
        assert_eq!(extra_sample(plain, index).unwrap().band, expected_plain);
        assert_eq!(extra_sample(none, index).unwrap().band, 0);
    }
}

#[test]
fn the_ranking_is_placed_by_the_first_modified_candidate() {
    let graph = Graph::new(4, [(0, 1), (1, 2), (2, 3)]);
    let given = [1; 4];
    let cell = OnceCell::new();
    let adjacency = OnceCell::new();
    let base_seed = 17;
    let modified = [ModifiedWeights::Ranked {
        cell: &cell,
        graph: &graph,
        adjacency: &adjacency,
        dim: 1,
        rounds: 8,
        seed: base_seed,
        deadline: None,
    }];
    let plan = Schedule {
        modified: &modified,
        fixed_runs: 3,
        ..schedule(base_seed, false, &given)
    };

    // The plain pass draws nothing from the ranking.
    for index in 0..46 {
        assert_eq!(extra_sample(plan, index).unwrap().pass, Pass::Plain);
    }
    assert!(cell.get().is_none(), "the plain pass placed the ranking");
    // The first fixed order on the ranking places it and runs on it.
    let first = extra_sample(plan, 46).unwrap();
    let ranking = cell
        .get()
        .expect("the first modified candidate places the ranking");
    assert_eq!(ranking.len(), 4);
    assert_eq!(first.pass, Pass::Modified { index: 0 });
    assert_eq!(
        first.order,
        EngineOrder::Public(Order::MinDegreeSampled { weights: ranking })
    );
    // The restarts after the modified pass stay on the caller's weights.
    let restart = extra_sample(plan, 46 + 3 + 46).unwrap();
    assert_eq!(restart.pass, Pass::Plain);
    assert_eq!(
        restart.order,
        EngineOrder::Public(Order::MinFillSampled { weights: &given })
    );
}

#[test]
fn a_series_hedge_runs_one_weighted_stage_per_weighting() {
    let graph = Graph::new(3, [(0, 1), (1, 2)]);
    let given = [1; 3];
    let first = [7, 1, 4];
    let second = [4, 7, 1];
    let base_seed = 17;
    let (first_cell, second_cell) = (OnceCell::new(), OnceCell::new());
    let adjacency = OnceCell::new();
    let modified = [
        placed(&graph, &first_cell, &adjacency, &first),
        placed(&graph, &second_cell, &adjacency, &second),
    ];
    let plan = hedged(base_seed, &modified, &given, 3);
    let unmodified = schedule(base_seed, false, &given);

    assert_plain_diverse_pass(plan, unmodified);
    for (stage, weights) in [(0u64, &first), (1, &second)] {
        assert_weighted_stage_schedule(plan, unmodified, base_seed, stage, weights);
    }
    assert_unmodified_restarts(plan, unmodified, 46 + 2 * (3 + 46));
}

#[test]
fn a_random_weighting_is_drawn_by_its_own_first_candidate() {
    let given = [1; 4];
    let base_seed = 17;
    let cells: [OnceCell<Vec<u32>>; 2] = std::array::from_fn(|_| OnceCell::new());
    let modified = [
        ModifiedWeights::Random {
            cell: &cells[0],
            count: 4,
            seed: hedge_random_seed(base_seed, 0),
        },
        ModifiedWeights::Random {
            cell: &cells[1],
            count: 4,
            seed: hedge_random_seed(base_seed, 1),
        },
    ];
    let plan = hedged(base_seed, &modified, &given, 3);

    for index in 0..46 {
        assert_eq!(extra_sample(plan, index).unwrap().pass, Pass::Plain);
    }
    assert!(
        cells.iter().all(|cell| cell.get().is_none()),
        "the plain pass drew weights it does not use",
    );
    let first = extra_sample(plan, 46).unwrap();
    let drawn = cells[0].get().expect("the first stage draws its weights");
    assert_eq!(first.pass, Pass::Modified { index: 0 });
    assert_eq!(
        first.order,
        EngineOrder::Public(Order::MinDegreeSampled { weights: drawn })
    );
    assert!(
        cells[1].get().is_none(),
        "the second stage drew before it ran",
    );
    let second = extra_sample(plan, 46 + 3 + 46).unwrap();
    let next = cells[1].get().expect("the second stage draws its weights");
    assert_eq!(second.pass, Pass::Modified { index: 1 });
    assert_eq!(
        second.order,
        EngineOrder::Public(Order::MinDegreeSampled { weights: next })
    );
    assert_ne!(drawn, next, "both stages drew the same weights");
    assert_ne!(drawn.as_slice(), given.as_slice());
}

#[test]
fn a_random_weighting_draws_off_every_other_stream() {
    // The seeds are the run's, one stride apart, and none of them lands on a
    // restart's seed.
    assert_eq!(hedge_random_seed(17, 0), 17 + 6_151);
    assert_eq!(hedge_random_seed(17, 1), 17 + 6_151 + 104_729);
    for stream in 0..8u64 {
        for sample_index in 0..2_000u64 {
            assert_ne!(hedge_random_seed(17, stream), sample_seed(17, sample_index));
        }
    }
}

/// `seconds` as a duration, for the stage-budget arithmetic.
fn secs(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

#[test]
fn a_weighted_stage_runs_only_while_the_reserve_holds_one_more() {
    // A plain pass of a second, ten seconds of soft budget left, half of them
    // for the stages after the first: five stages of a second each fit and the
    // sixth does not.
    let mut budget = StageBudget::new(secs(1), Some(secs(10)), 0.5);

    for stage in 0..5 {
        assert!(budget.fits(), "stage {stage} fits in the reserve");
        budget.charge(secs(1));
    }

    assert!(!budget.fits(), "the sixth stage overruns the reserve");
    assert_eq!(
        budget.refusal(),
        CandidateOutcome::StageSkipped {
            projected: secs(1),
            spent: secs(5),
            allowance: secs(5),
        },
    );
}

#[test]
fn a_plain_pass_that_nearly_filled_the_budget_runs_the_first_stage_and_no_more() {
    // 9.2 s of a 30 s budget on the plain pass. The first stage runs whatever
    // the reserve is; it costs 9.2 s as well, and against the 9.4 s half the
    // remainder leaves, a second stage does not fit.
    let mut budget = StageBudget::new(
        Duration::from_millis(9_200),
        Some(Duration::from_millis(18_800)),
        0.5,
    );

    assert!(
        budget.fits(),
        "a hedge runs one weighted stage on any budget"
    );
    budget.charge(Duration::from_millis(9_200));

    assert!(!budget.fits());
    assert_eq!(
        budget.refusal(),
        CandidateOutcome::StageSkipped {
            projected: Duration::from_millis(9_200),
            spent: Duration::from_millis(9_200),
            allowance: Duration::from_millis(9_400),
        },
    );
}

#[test]
fn without_a_soft_budget_every_stage_of_the_series_runs() {
    // No soft budget, so there is no restart time the stages could take, and an
    // expensive plain pass says nothing about how many of them run. All eight
    // stages of the default series run, and that stays cheap: without a
    // deadline the diverse pass does not run either, so a stage there is the
    // fixed orders that read weights and nothing else.
    let mut budget = StageBudget::new(Duration::from_secs(600), None, 0.5);

    for stage in 0..super::MAX_HEDGE_PASSES {
        assert!(budget.fits(), "stage {stage} of the series must run");
        budget.charge(Duration::from_secs(600));
    }
}

#[test]
fn a_stage_cheaper_than_the_plain_pass_is_what_the_next_one_is_projected_at() {
    // Four seconds on the plain pass, 4.5 s of reserve.
    let mut budget = StageBudget::new(secs(4), Some(secs(9)), 0.5);
    assert_eq!(budget.projected(), secs(4));
    assert!(budget.fits());

    // The incumbent bounded the first stage, so it cost a second, and the
    // second stage is projected at that rather than at the plain pass — which
    // is what lets it run at all.
    budget.charge(secs(1));
    assert_eq!(budget.projected(), secs(1));
    assert!(budget.fits());

    // A stage longer than the plain pass does not raise the projection above
    // it, and the spend is what refuses the next one.
    budget.charge(secs(6));
    assert_eq!(budget.projected(), secs(4));
    assert!(!budget.fits());
}

#[test]
fn a_run_with_no_soft_budget_bounds_no_stage() {
    let mut budget = StageBudget::new(secs(30), None, 0.5);

    for stage in 0..super::MAX_HEDGE_PASSES {
        assert!(budget.fits(), "stage {stage} has nothing to overrun");
        budget.charge(secs(30));
    }
}

#[test]
fn a_stage_that_needs_a_window_is_refused_on_a_run_with_none() {
    let refuse = |config: PortfolioConfig, stage: &str| {
        let message = validate(config)
            .expect_err("the configuration is not usable")
            .to_string();
        assert!(
            message.contains(stage) && message.contains("no soft budget"),
            "{message:?} does not name {stage} and the missing budget",
        );
    };

    let base = PortfolioConfig::standard();
    refuse(base.with_bipartite_lift(4.0), "bipartite lift");
    refuse(base.with_recombination(2_000), "recombination stage");
    refuse(base.with_merge_loop(2_000), "merge loop");
    refuse(base.with_local_merge(2_000), "local re-triangulation stage");

    // The same four with a budget to take the share out of, and the budgeted
    // standard set, which turns all four on itself.
    let budget = Duration::from_millis(500);
    let funded = base.with_soft_budget(budget);
    assert!(validate(funded.with_bipartite_lift(4.0)).is_ok());
    assert!(validate(funded.with_recombination(2_000)).is_ok());
    assert!(validate(funded.with_merge_loop(2_000)).is_ok());
    assert!(validate(funded.with_local_merge(2_000)).is_ok());
    assert!(validate(PortfolioConfig::standard_with_budget(budget)).is_ok());
    assert!(validate(base).is_ok());
}

#[test]
fn alternating_with_a_band_of_zero_is_refused() {
    let message = validate(
        PortfolioConfig::standard()
            .with_sample_band(0)
            .with_sample_band_alternate(true),
    )
    .expect_err("the configuration is not usable")
    .to_string();
    assert!(
        message.contains("alternating sample band"),
        "{message:?} does not name the band",
    );
    // Either half on its own is a setting the run can act on.
    assert!(validate(PortfolioConfig::standard().with_sample_band(0)).is_ok());
    assert!(
        validate(
            PortfolioConfig::standard()
                .with_sample_band(4)
                .with_sample_band_alternate(true)
        )
        .is_ok()
    );
}

#[test]
fn a_reserve_outside_the_unit_interval_is_refused() {
    let refuse = |fraction: f64| {
        let message = validate(PortfolioConfig::standard().with_hedge_reserve(fraction))
            .expect_err("the configuration is not usable")
            .to_string();
        assert!(
            message.contains("hedge reserve"),
            "{message:?} does not mention the reserve",
        );
    };

    refuse(0.0);
    refuse(-0.5);
    refuse(1.5);
    refuse(f64::NAN);
    assert!(
        validate(PortfolioConfig::standard().with_hedge_reserve(1.0)).is_ok(),
        "the whole of what is left is a usable reserve",
    );
}

#[test]
fn the_sizes_settle_the_class_outside_the_band_and_leave_it_open_inside() {
    let full = super::config::MAX_RESIDUAL_FOR_FULL_SCHEDULE;
    let limit = super::config::DEFAULT_MAX_RESIDUAL_FOR_EXPENSIVE_ORDERS;
    assert!(limit > full, "the default limit opens a band");

    // Up to the line the whole schedule runs however expensive a pass looks, so
    // a budget can only add residuals to the ones the line already took.
    assert_eq!(Residual::from_size(1, limit), Some(Residual::Ordinary));
    assert_eq!(Residual::from_size(full, limit), Some(Residual::Ordinary));
    // Past the caller's limit the paced schedule is declined by size, which is
    // where the first candidate runs; what a pass costs can still hand it back.
    assert_eq!(Residual::from_size(limit + 1, limit), Some(Residual::Large));
    // In between the first candidate decides.
    assert_eq!(Residual::from_size(full + 1, limit), None);
    assert_eq!(Residual::from_size(limit, limit), None);

    // A limit at the line leaves no band, and lowered further everything over
    // it is large.
    assert_eq!(Residual::from_size(full, full), Some(Residual::Ordinary));
    assert_eq!(Residual::from_size(full + 1, full), Some(Residual::Large));
    assert_eq!(Residual::from_size(99, 99), Some(Residual::Ordinary));
    assert_eq!(Residual::from_size(100, 99), Some(Residual::Large));
}

#[test]
fn the_full_schedule_runs_while_the_budget_holds_enough_min_fill_passes() {
    let passes = super::config::FULL_SCHEDULE_PASSES;
    let soft = crate::meter::now() + Duration::from_millis(4_750);
    let fits = Duration::from_millis((4_700.0 / passes) as u64);
    let over = Duration::from_millis((4_750.0 / passes) as u64 + 100);

    // In the band the cost of a pass decides.
    assert_eq!(
        Residual::from_measurement(fits, Some(soft)),
        Residual::Ordinary
    );
    assert_eq!(
        Residual::from_measurement(over, Some(soft)),
        Residual::Admitted
    );

    // A run with no soft budget has no window to take a share of, so nothing
    // in the band runs the schedule.
    assert_eq!(
        Residual::from_measurement(Duration::ZERO, None),
        Residual::Admitted
    );
}

#[test]
fn the_paced_schedule_runs_past_the_limit_while_the_budget_holds_two_passes() {
    let passes = super::config::PACED_SCHEDULE_PASSES;

    // The soft budgets a sixty-second and a five-minute wall give the library
    // at the comparison protocol, which halves the wall and keeps 250 ms back
    // to write the answer out.
    for budget in [29_750.0, 149_750.0] {
        let soft = crate::meter::now() + Duration::from_millis(budget as u64);
        let fits = Duration::from_millis((0.9 * budget / passes) as u64);
        let over = Duration::from_millis((budget / passes) as u64 + 200);
        assert_eq!(
            Residual::paced_above_the_limit(fits, Some(soft)),
            Residual::Admitted,
            "a {budget} ms budget holds two passes of {fits:?}",
        );
        assert_eq!(
            Residual::paced_above_the_limit(over, Some(soft)),
            Residual::Large,
            "a {budget} ms budget does not hold two passes of {over:?}",
        );
    }

    // A run with no soft budget has no window to price a pass against, so the
    // size is the whole rule, as it was before the budget was consulted here.
    assert_eq!(
        Residual::paced_above_the_limit(Duration::ZERO, None),
        Residual::Large,
    );
}

#[test]
fn the_ten_second_protocol_admits_nothing_past_the_limit() {
    // 400 ms is well under what a first min-degree candidate costs over a
    // residual past the line at this budget: the largest corpus graphs spend
    // most of the 4,750 ms on that candidate. Even so the estimated pass is
    // more than half of what is left, so the schedule stays what it was.
    let cost = Duration::from_millis(400);
    let estimate = super::residual::min_fill_estimate(Order::MinDegree, cost);
    let soft = crate::meter::now() + Duration::from_millis(4_750 - 400);
    assert_eq!(
        Residual::paced_above_the_limit(estimate, Some(soft)),
        Residual::Large,
        "a {estimate:?} pass does not fit half of what a ten-second wall leaves",
    );

    // The same candidate at a five-minute wall pays for the pass.
    let soft = crate::meter::now() + Duration::from_millis(149_750 - 400);
    assert_eq!(
        Residual::paced_above_the_limit(estimate, Some(soft)),
        Residual::Admitted,
    );
}

#[test]
fn a_min_fill_pass_is_a_multiple_of_the_first_min_degree_candidate() {
    let weights = [1; 4];
    let cost = Duration::from_millis(100);

    assert_eq!(
        super::residual::min_fill_estimate(Order::MinDegree, cost),
        cost.mul_f64(super::config::MIN_FILL_COST_MULTIPLE)
    );
    // A portfolio whose first candidate is already a min-fill order has
    // measured the pass rather than estimated it.
    assert_eq!(
        super::residual::min_fill_estimate(Order::MinFillSampled { weights: &weights }, cost),
        cost
    );
}

#[test]
fn an_expensive_initial_order_on_an_admitted_residual_stops_at_half_the_budget_left() {
    let before = crate::meter::now();
    let soft_deadline = before + Duration::from_secs(1);
    let hard_deadline = soft_deadline + Duration::from_secs(1);

    // Half of what the restarts' own deadline has left, so the restarts keep
    // the rest. The first argument is that deadline, whatever the size rule
    // made it; here a one-second window stands in for it.
    let cutoff = super::schedule::admitted_cutoff(Some(soft_deadline), Some(hard_deadline))
        .expect("a restart deadline gives a cutoff");
    let allowed = cutoff.saturating_duration_since(before);
    assert!(
        allowed >= Duration::from_millis(450) && allowed <= Duration::from_millis(501),
        "half of a one-second window, got {allowed:?}"
    );
    // With no restart deadline there is nothing to halve, so the order runs to
    // the portfolio's hard deadline as it would below the band.
    assert_eq!(
        super::schedule::admitted_cutoff(None, Some(hard_deadline)),
        Some(hard_deadline)
    );

    let admitted = elimination_stop(
        EliminationPhase::AdmittedInitial(Some(cutoff)),
        Some(soft_deadline),
        Some(hard_deadline),
        Some(17),
    );
    let ordinary = elimination_stop(
        EliminationPhase::Initial,
        Some(soft_deadline),
        Some(hard_deadline),
        Some(17),
    );

    // The order runs to its own cutoff, under the incumbent width bound.
    assert_eq!(admitted.hard_deadline, Some(cutoff));
    assert_eq!(admitted.soft_deadline, Some(soft_deadline));
    assert_eq!(admitted.width_bound, Some(17));
    // A residual inside the default limit keeps the whole window.
    assert_eq!(ordinary.hard_deadline, Some(hard_deadline));
    // A sampled min-fill order is labelled the portfolio's own candidate in
    // either initial phase, and a restart only in the sampling phase.
    let weights = [1; 4];
    let order = Order::MinFillSampled { weights: &weights };
    assert_eq!(
        super::schedule::stage_of(order, EliminationPhase::AdmittedInitial(Some(cutoff))),
        Stage::MinFill
    );
    assert_eq!(
        super::schedule::stage_of(order, EliminationPhase::ExtraSampling),
        Stage::Sample
    );
}

#[test]
fn the_patience_rule_waits_in_proportion_to_the_restarts_already_run() {
    let rule = SamplingPatience::Halving { min_restarts: 50 };
    let many = u64::MAX;

    assert!(
        !rule.stalled(49, None, many),
        "the first restarts always run"
    );
    assert!(
        rule.stalled(50, None, many),
        "50 restarts and none of them improved anything"
    );
    assert!(
        !rule.stalled(50, Some(25), many),
        "an improvement at the halfway mark buys the other half"
    );
    assert!(rule.stalled(50, Some(24), many));
    assert!(
        !rule.stalled(400, Some(200), many),
        "the patience grows with the list"
    );
    assert!(rule.stalled(400, Some(199), many));
    assert!(
        !SamplingPatience::Off.stalled(1_000_000, None, many),
        "off, nothing stops the restarts but their count or their deadline"
    );
}

#[test]
fn the_trailing_candidate_keeps_its_window_until_the_rule_is_asked_for() {
    let long = super::config::FLOWCUTTER_CANDIDATE_BASE_WINDOW * 4;
    let short = super::config::FLOWCUTTER_CANDIDATE_BASE_WINDOW;
    let rule = SamplingPatience::Halving { min_restarts: 200 };
    // What the rest of the schedule took, longer than the window here so the
    // share is what binds.
    let spent = long;

    assert_eq!(
        super::flowcutter_tail::flowcutter_candidate_limits(long, SamplingPatience::Off, spent).0,
        None,
        "off, a long window is what ends the tail"
    );
    assert_eq!(
        super::flowcutter_tail::flowcutter_candidate_limits(long, rule, spent).0,
        Some(super::config::FLOWCUTTER_CANDIDATE_BASE_WINDOW),
        "on, a long window is cut to the base window"
    );
    assert_eq!(
        super::flowcutter_tail::flowcutter_candidate_limits(short, rule, spent).0,
        super::flowcutter_tail::flowcutter_candidate_limits(short, SamplingPatience::Off, spent).0,
        "a short window carries its own patience either way"
    );
}

#[test]
fn a_far_deadline_leaves_the_tail_no_more_patience_than_the_schedule_took() {
    let rule = SamplingPatience::Halving { min_restarts: 200 };
    let hour = Duration::from_secs(3_600);
    // The restarts stalled after two seconds, so the tail waits two seconds
    // rather than half the hour it was handed.
    let spent = Duration::from_secs(2);

    assert_eq!(
        super::flowcutter_tail::flowcutter_candidate_limits(hour, rule, spent).0,
        Some(spent),
        "the schedule's own time caps the patience where it is the smaller"
    );
    assert_eq!(
        super::flowcutter_tail::flowcutter_candidate_limits(hour, rule, hour).0,
        Some(super::config::FLOWCUTTER_CANDIDATE_BASE_WINDOW),
        "and the base window caps it where the schedule was long"
    );
    assert_eq!(
        super::flowcutter_tail::flowcutter_candidate_limits(hour, rule, Duration::from_millis(1)).0,
        Some(super::config::FLOWCUTTER_CANDIDATE_PATIENCE),
        "and the floor still stands under it"
    );
}

#[test]
fn the_floor_never_passes_half_of_what_the_schedule_draws() {
    let rule = SamplingPatience::Halving { min_restarts: 200 };

    assert!(
        !rule.stalled(199, None, u64::MAX),
        "with restarts to spare the floor is the figure asked for"
    );
    assert!(rule.stalled(200, None, u64::MAX));
    assert!(
        !rule.stalled(49, None, 100),
        "on a list of 100 the floor is 50"
    );
    assert!(
        rule.stalled(50, None, 100),
        "so the rule can still fire before the list runs out"
    );
}

#[test]
fn an_extra_sample_stops_at_the_restart_deadline() {
    let restart_deadline = Instant::now() + Duration::from_secs(1);
    let hard_deadline = restart_deadline + Duration::from_secs(1);
    let stop = elimination_stop(
        EliminationPhase::ExtraSampling,
        Some(restart_deadline),
        Some(hard_deadline),
        Some(17),
    );

    assert_eq!(stop.soft_deadline, Some(restart_deadline));
    assert_eq!(stop.hard_deadline, Some(restart_deadline));
    assert_eq!(stop.width_bound, Some(17));
}

#[test]
fn a_candidate_stopped_at_the_soft_cutoff_does_not_end_the_portfolio() {
    // 900 vertices keeps the residual above CHEAP_MODE_MAX_ACTIVE, so the
    // deterministic min-degree candidate stops at the soft cutoff and the
    // engine completes what is left as one bag.
    let graph = grid(30);
    let weights = vec![0u32; graph.num_vertices() as usize];
    let config = PortfolioConfig::standard()
        .with_soft_budget(Duration::from_nanos(1))
        .with_hard_budget(Duration::from_secs(30))
        .with_flowcutter(Duration::from_secs(2))
        .with_hedge(Hedge::Off);

    let mut seen: Vec<(Stage, CandidateOutcome)> = Vec::new();
    let decomposition = super::decompose_traced(&graph, &weights, 0, config, &mut |candidate| {
        seen.push((candidate.stage, candidate.outcome));
    })
    .unwrap();

    decomposition.validate(&graph).unwrap();
    let (stage, outcome) = *seen
        .first()
        .expect("the portfolio runs its first candidate");
    assert_eq!(stage, Stage::MinDegree);
    assert!(
        matches!(outcome, CandidateOutcome::Produced { .. }),
        "the soft cutoff left a decomposition behind, so the candidate produced one: {outcome:?}"
    );
    assert!(
        seen.iter().any(|(stage, _)| *stage == Stage::FlowCutter),
        "the trailing FlowCutter slot still has the rest of the hard budget: {seen:?}"
    );
}

#[test]
fn a_short_budget_still_runs_the_diverse_pass_and_the_flowcutter_candidate() {
    // A hundred vertices, so the initial orders cost a fraction of a
    // millisecond of the 300 the budget gives them and both admissions hold.
    let graph = grid(10);
    let weights = vec![1u32; graph.num_vertices() as usize];
    let config = PortfolioConfig::standard_with_budget(Duration::from_millis(300));

    let mut seen: Vec<Stage> = Vec::new();
    let decomposition = super::decompose_traced(&graph, &weights, 0, config, &mut |candidate| {
        seen.push(candidate.stage);
    })
    .unwrap();

    decomposition.validate(&graph).unwrap();
    assert!(
        seen.iter()
            .any(|stage| matches!(stage, Stage::Diverse { .. })),
        "the diverse pass fits in what the restarts have: {seen:?}"
    );
    assert!(
        seen.contains(&Stage::FlowCutter),
        "the trailing FlowCutter candidate has a window it can be seeded in: {seen:?}"
    );
}

/// A ring with two chords per vertex: cheap to build, and sparse enough that
/// its size rather than its density is what makes FlowCutter slow on it.
fn ring_with_chords(vertices: u32) -> Graph {
    let mut edges = Vec::with_capacity(3 * vertices as usize);
    for vertex in 0..vertices {
        edges.push((vertex, (vertex + 1) % vertices));
        edges.push((vertex, (vertex + 7) % vertices));
        edges.push((vertex, (vertex + 53) % vertices));
    }
    Graph::new(vertices, edges)
}

#[test]
fn the_flowcutter_slot_declines_a_graph_it_could_not_stop_on() {
    // A 20x20 grid needs a few milliseconds of setup and a restart, so even a
    // 200-millisecond window is enough for it.
    let small = grid(20);
    let candidate = super::flowcutter_tail::flowcutter_candidate(
        &small,
        Duration::from_millis(200),
        None,
        Spent::unmeasured(),
        SamplingPatience::Off,
    )
    .unwrap();
    assert!(candidate.is_some(), "a small graph fits a short window");

    // 60,000 vertices and 180,000 edges put setup and one restart at about
    // nine seconds, and the backend cannot stop before finishing that restart.
    let large = ring_with_chords(60_000);
    let candidate = super::flowcutter_tail::flowcutter_candidate(
        &large,
        Duration::from_millis(4_750),
        None,
        Spent::unmeasured(),
        SamplingPatience::Off,
    )
    .unwrap();
    assert!(
        candidate.is_none(),
        "a graph whose first restart outlasts the window is declined"
    );
}

#[test]
fn the_restarts_keep_a_flowcutter_reserve_at_the_end_of_the_hard_window() {
    let start = crate::meter::now();
    // The ten-second protocol: a soft budget the trailing candidate stops well
    // short of, and its hard window of twice that.
    let base = super::config::FLOWCUTTER_CANDIDATE_BASE_WINDOW;
    let soft = start + base;
    let hard = soft + base;
    let tail = Some(base);

    // At or below the caller's limit the restarts run into the hard window and
    // stop a reserve short of its end.
    assert_eq!(
        restart_deadline(Residual::Ordinary, Some(soft), Some(hard), None, tail),
        Some(hard - FLOWCUTTER_RESERVE),
    );
    assert_eq!(
        restart_deadline(Residual::Admitted, Some(soft), Some(hard), None, tail),
        Some(hard - FLOWCUTTER_RESERVE),
    );

    // Past the limit the soft deadline stands, so the second stage stays with
    // the trailing FlowCutter candidate.
    assert_eq!(
        restart_deadline(Residual::Large, Some(soft), Some(hard), None, tail),
        Some(soft),
    );

    // An ordinary residual keeps the fixed reserve whatever the tail's budget
    // is: only the admitted class hands the tail the second stage.
    let long_soft = start + secs(30);
    let long_hard = long_soft + secs(30);
    assert_eq!(
        restart_deadline(
            Residual::Ordinary,
            Some(long_soft),
            Some(long_hard),
            None,
            Some(secs(30)),
        ),
        Some(long_hard - FLOWCUTTER_RESERVE),
    );

    // A hard window shorter than the reserve would put the restarts before the
    // soft deadline, so the soft deadline stands.
    let tight = soft + Duration::from_millis(750);
    assert_eq!(
        restart_deadline(Residual::Ordinary, Some(soft), Some(tight), None, tail),
        Some(soft),
    );

    // No budget, so no hard window to run into.
    assert_eq!(
        restart_deadline(Residual::Ordinary, None, None, None, tail),
        None,
    );
}

#[test]
fn a_large_residual_takes_the_second_stage_flowcutter_declined() {
    let start = crate::meter::now();
    let soft = start + secs(5);
    let hard = start + secs(10);
    let writeout = Duration::from_millis(200);
    // Long enough that an admitted residual would hand the tail the second
    // stage, had the tail not declined it.
    let tail = Some(secs(5));

    // FlowCutter will not run at this size, so the handover is all either of
    // the larger classes keeps back: an admitted residual reserves it instead
    // of the wider FlowCutter window, and a large one instead of stopping at
    // the soft deadline half way through the window.
    assert_eq!(
        restart_deadline(
            Residual::Admitted,
            Some(soft),
            Some(hard),
            Some(writeout),
            tail
        ),
        Some(hard - writeout),
    );
    assert_eq!(
        restart_deadline(
            Residual::Large,
            Some(soft),
            Some(hard),
            Some(writeout),
            tail
        ),
        Some(hard - writeout),
    );

    // An ordinary residual keeps the FlowCutter reserve whatever the writeout
    // reserve says, since the trailing candidate does run at that size.
    assert_eq!(
        restart_deadline(
            Residual::Ordinary,
            Some(soft),
            Some(hard),
            Some(writeout),
            tail
        ),
        Some(hard - FLOWCUTTER_RESERVE),
    );

    // A writeout reserve wider than the whole second stage leaves the soft
    // deadline where it was.
    assert_eq!(
        restart_deadline(Residual::Large, Some(soft), Some(hard), Some(secs(6)), tail),
        Some(soft),
    );
}

#[test]
fn the_measurement_decides_where_the_initial_loop_stops() {
    let start = crate::meter::now();
    let soft = start + secs(5);
    let hard = start + secs(10);
    let writeout = Duration::from_millis(200);

    // A residual above the vertex line that the measurement puts on the whole
    // schedule: its cheap candidates finish inside the soft deadline and the
    // loop stops there, leaving the rest of the window to the restarts and the
    // trailing FlowCutter candidate, whose reserve stands whatever the handover
    // asked before the class was known.
    let tail = Some(super::config::FLOWCUTTER_CANDIDATE_BASE_WINDOW);
    let promoted = super::schedule::Classified::new(
        Residual::Ordinary,
        Some(writeout),
        tail,
        Some(soft),
        Some(hard),
    );
    assert_eq!(promoted.restart_deadline, Some(hard - FLOWCUTTER_RESERVE));
    assert_eq!(promoted.initial_deadline, Some(soft));
    assert_eq!(promoted.initial_cutoff, Some(soft));

    // The same residual paced: the loop keeps starting candidates as long as
    // the restarts run, while each candidate's own search still ends at the
    // soft deadline. That is what the measurement decides between.
    let paced =
        super::schedule::Classified::new(Residual::Admitted, None, tail, Some(soft), Some(hard));
    assert_eq!(paced.restart_deadline, Some(hard - FLOWCUTTER_RESERVE));
    assert_eq!(paced.initial_deadline, Some(hard - FLOWCUTTER_RESERVE));
    assert_eq!(paced.initial_cutoff, Some(soft));

    // Paced, on a graph FlowCutter declined: the elimination has the second
    // stage and keeps back only the handover.
    let handed_over = super::schedule::Classified::new(
        Residual::Admitted,
        Some(writeout),
        tail,
        Some(soft),
        Some(hard),
    );
    assert_eq!(handed_over.restart_deadline, Some(hard - writeout));
    assert_eq!(handed_over.initial_deadline, Some(hard - writeout));
    assert_eq!(handed_over.initial_cutoff, Some(soft));
}

#[test]
fn a_promoted_residual_prices_the_diverse_pass_against_the_restarts_window() {
    // A run 4,000 ms into a 4,750 ms soft budget and its 9,500 ms hard one,
    // with six initial orders behind it. Promoted to the whole schedule, the
    // pass is offered at all, and what it is priced against is the restarts'
    // deadline out in the hard window rather than the 750 ms the soft one has
    // left.
    let now = crate::meter::now();
    let soft = now + Duration::from_millis(750);
    let hard = now + Duration::from_millis(5_500);
    let spent = Duration::from_millis(4_000);

    let promoted = super::schedule::Classified::new(
        Residual::Ordinary,
        None,
        Some(Duration::from_millis(4_750)),
        Some(soft),
        Some(hard),
    );
    assert_eq!(promoted.restart_deadline, Some(hard - FLOWCUTTER_RESERVE));

    assert!(super::schedule::diverse_pass_fits(
        spent,
        6,
        promoted.restart_deadline
    ));
    assert!(!super::schedule::diverse_pass_fits(spent, 6, Some(soft)));
}

#[test]
fn the_second_stage_is_declined_for_a_graph_flowcutter_cannot_stop_on() {
    let start = crate::meter::now();
    let soft = start + Duration::from_millis(4_750);
    let hard = start + Duration::from_millis(9_500);
    let config = PortfolioConfig::standard_with_budget(Duration::from_millis(4_750));

    // The same 60,000-vertex graph the trailing candidate declines when it is
    // finally reached: asking before the schedule is fixed gives the same
    // answer, which is what lets the elimination have the second stage.
    let large = ring_with_chords(60_000);
    assert!(
        super::flowcutter_tail::flowcutter_declines_second_stage(
            &large,
            config,
            Some(soft),
            Some(hard)
        ),
        "a graph whose first restart outlasts the second stage is declined up front",
    );

    // A 20x20 grid runs in a fraction of it, so the second stage is FlowCutter's
    // and the elimination does not take it.
    assert!(
        !super::flowcutter_tail::flowcutter_declines_second_stage(
            &grid(20),
            config,
            Some(soft),
            Some(hard)
        ),
        "a small graph is admitted, so the second stage stays with FlowCutter",
    );

    // With no trailing candidate configured nothing else wants the second stage.
    assert!(
        super::flowcutter_tail::flowcutter_declines_second_stage(
            &grid(20),
            PortfolioConfig::standard(),
            Some(soft),
            Some(hard),
        ),
        "a portfolio without the trailing candidate declines it",
    );

    // With no hard deadline there is no second stage to hand over.
    assert!(
        !super::flowcutter_tail::flowcutter_declines_second_stage(&grid(20), config, None, None),
        "an unbudgeted run leaves the schedule alone",
    );

    // A short budget carries the trailing candidate as well, so the work model
    // decides the second stage there too rather than the length of the budget:
    // the same large graph is declined and the same grid is not.
    let short_soft = start + Duration::from_millis(1_250);
    let short_hard = start + Duration::from_millis(2_500);
    let short = PortfolioConfig::standard_with_budget(Duration::from_millis(1_250));
    assert!(
        super::flowcutter_tail::flowcutter_declines_second_stage(
            &large,
            short,
            Some(short_soft),
            Some(short_hard)
        ),
        "a graph too large to be stopped inside a 4.75 s stage is declined in a 1.25 s one",
    );
    assert!(
        !super::flowcutter_tail::flowcutter_declines_second_stage(
            &grid(20),
            short,
            Some(short_soft),
            Some(short_hard),
        ),
        "a small graph is admitted at a short budget, so the second stage is still FlowCutter's",
    );
}

#[test]
fn a_long_second_stage_goes_back_to_the_candidate_the_whole_reserve_would_decline() {
    let start = crate::meter::now();
    // Two restarts of this graph are modelled at 17.4 seconds and its setup
    // plus first restart at 13.5, so the whole reserve declines it on any
    // window shorter than 30.9 seconds.
    let graph = ring_with_chords(82_000);
    let reserve = super::flowcutter_tail::flowcutter_reserve(&graph, Spent::unmeasured());
    assert!(
        !super::flowcutter_tail::flowcutter_runs_in(&graph, secs(30) - reserve),
        "the whole reserve leaves too little of a 30-second stage to start in",
    );

    // At the ten-second protocol the window is the base window, the whole
    // reserve comes off it, and the elimination candidates take the stage.
    assert!(
        super::flowcutter_tail::flowcutter_declines_second_stage(
            &graph,
            PortfolioConfig::standard_with_budget(Duration::from_millis(4_750)),
            Some(start + Duration::from_millis(4_750)),
            Some(start + Duration::from_millis(9_500)),
        ),
        "a 4.75-second stage is declined, so the elimination has it",
    );

    // Over the base window the reserve stops at half the stage, which leaves
    // more than the graph needs, so the candidate keeps the stage and the
    // elimination stops at the soft deadline.
    assert!(
        !super::flowcutter_tail::flowcutter_declines_second_stage(
            &graph,
            PortfolioConfig::standard_with_budget(secs(30)),
            Some(start + secs(30)),
            Some(start + secs(60)),
        ),
        "half of a 30-second stage is enough, so the candidate keeps it",
    );
}

#[test]
fn the_writeout_reserve_grows_with_the_residual() {
    let small = grid(20);
    assert_eq!(
        super::schedule::writeout_reserve(&small, small.num_vertices() as usize),
        super::schedule::MIN_WRITEOUT_RESERVE,
        "a small graph is bagged and written out inside the floor",
    );

    // Bagging the residual is the larger of the two terms, so a graph whose
    // preprocessing leaves little behind keeps a smaller reserve than the same
    // graph with all of it left.
    let medium = ring_with_chords(150_000);
    let whole = super::schedule::writeout_reserve(&medium, medium.num_vertices() as usize);
    let reduced = super::schedule::writeout_reserve(&medium, 40_000);
    assert!(
        whole > reduced && reduced > super::schedule::MIN_WRITEOUT_RESERVE,
        "150,000 vertices need more than 40,000 of them do, and both more \
         than the floor: {whole:?} against {reduced:?}",
    );

    // The handover stops growing with the graph, so the reserve does too, and
    // the elimination keeps a share of the second stage however large the
    // residual is.
    let large = ring_with_chords(500_000);
    let capped = super::schedule::writeout_reserve(&large, large.num_vertices() as usize);
    assert_eq!(
        capped,
        super::schedule::MAX_WRITEOUT_RESERVE,
        "half a million vertices reserve the ceiling, not more",
    );
    assert!(
        capped < Duration::from_millis(4_750),
        "the ceiling leaves the elimination part of the second stage: {capped:?}",
    );
}

#[test]
fn an_admitted_residual_runs_its_candidates_and_restarts_to_the_hard_window() {
    let start = crate::meter::now();
    let base = super::config::FLOWCUTTER_CANDIDATE_BASE_WINDOW;
    let soft = start + base;
    let hard = soft + base;

    // On a budget the trailing candidate stops well short of, the restarts stop
    // a reserve short of the hard deadline, as they do below the band.
    let restart = restart_deadline(Residual::Admitted, Some(soft), Some(hard), None, Some(base));
    assert_eq!(restart, Some(hard - FLOWCUTTER_RESERVE));

    // The initial loop starts another candidate for as long as that same
    // deadline has time left, so a first candidate that spends the whole soft
    // budget does not end the schedule.
    assert_eq!(
        super::schedule::initial_candidate_deadline(Residual::Admitted, Some(soft), restart),
        restart,
    );

    // What leaves room for that second candidate: the first one's own search
    // still ends at the soft deadline.
    assert_eq!(
        super::schedule::initial_search_cutoff(Residual::Admitted, Some(soft), restart),
        Some(soft),
    );

    // Below the band both are the soft deadline: the schedule of cheap
    // candidates finishes inside it and the rest of the window is the restarts'.
    assert_eq!(
        super::schedule::initial_candidate_deadline(Residual::Ordinary, Some(soft), restart),
        Some(soft),
    );
    assert_eq!(
        super::schedule::initial_search_cutoff(Residual::Ordinary, Some(soft), restart),
        Some(soft),
    );
}

#[test]
fn an_admitted_residual_leaves_a_long_tail_the_whole_second_stage() {
    let start = crate::meter::now();
    let base = super::config::FLOWCUTTER_CANDIDATE_BASE_WINDOW;

    // A budget the trailing candidate would run to the end of: the restarts and
    // the initial loop both stop at the soft deadline and the second stage is
    // the tail's.
    let soft = start + secs(30);
    let hard = soft + secs(30);
    let restart = restart_deadline(
        Residual::Admitted,
        Some(soft),
        Some(hard),
        None,
        Some(secs(30)),
    );
    assert_eq!(restart, Some(soft));
    assert_eq!(
        super::schedule::initial_candidate_deadline(Residual::Admitted, Some(soft), restart),
        Some(soft),
    );

    // The switch is the base window itself, read from the tail's budget.
    let short_soft = start + base;
    let short_hard = short_soft + base;
    for (budget, reserve) in [
        (None, FLOWCUTTER_RESERVE),
        (Some(base), FLOWCUTTER_RESERVE),
        (Some(base - Duration::from_millis(1)), FLOWCUTTER_RESERVE),
        (Some(base + Duration::from_millis(1)), base),
    ] {
        assert_eq!(
            super::flowcutter_tail::admitted_flowcutter_reserve(base, budget),
            reserve,
            "a tail budget of {budget:?}",
        );
        let expected = match short_hard.checked_sub(reserve) {
            Some(stop) if stop > short_soft => stop,
            _ => short_soft,
        };
        assert_eq!(
            restart_deadline(
                Residual::Admitted,
                Some(short_soft),
                Some(short_hard),
                None,
                budget,
            ),
            Some(expected),
            "a tail budget of {budget:?}",
        );
    }
}

#[test]
fn a_large_residual_reads_the_restart_deadline_for_both() {
    let start = crate::meter::now();
    let soft = start + secs(5);
    let hard = start + secs(10);
    let writeout = Duration::from_millis(200);

    // Past the caller's limit there is no cheaper candidate waiting behind the
    // first, so its search runs as long as the loop does. While FlowCutter
    // holds the second stage that is the soft deadline.
    let held = restart_deadline(Residual::Large, Some(soft), Some(hard), None, Some(secs(5)));
    assert_eq!(held, Some(soft));
    assert_eq!(
        super::schedule::initial_candidate_deadline(Residual::Large, Some(soft), held),
        Some(soft),
    );
    assert_eq!(
        super::schedule::initial_search_cutoff(Residual::Large, Some(soft), held),
        Some(soft),
    );

    // On a graph FlowCutter declined, both run to the end of the hard window
    // less the handover.
    let declined = restart_deadline(
        Residual::Large,
        Some(soft),
        Some(hard),
        Some(writeout),
        Some(secs(5)),
    );
    assert_eq!(declined, Some(hard - writeout));
    assert_eq!(
        super::schedule::initial_candidate_deadline(Residual::Large, Some(soft), declined),
        declined,
    );
    assert_eq!(
        super::schedule::initial_search_cutoff(Residual::Large, Some(soft), declined),
        declined,
    );
}

#[test]
fn a_restart_that_would_not_finish_in_time_is_not_started() {
    let now = crate::meter::now();
    let restart = Some(now + Duration::from_millis(500));
    let hard = Some(now + secs(2));

    assert!(
        restart_admitted(now, Duration::from_millis(400), [restart, hard]),
        "a restart that ends before both deadlines is admitted",
    );
    assert!(
        !restart_admitted(now, Duration::from_millis(600), [restart, hard]),
        "a restart that runs into the restart deadline is not",
    );
    assert!(
        !restart_admitted(now, secs(3), [None, hard]),
        "nor is one that runs past the hard deadline",
    );
    assert!(
        restart_admitted(now, secs(30), [None, None]),
        "with no deadline the count is what stops the restarts",
    );
}

#[test]
fn the_flowcutter_window_stops_the_reserve_short_of_the_hard_deadline() {
    let configured = Duration::from_millis(4_750);
    let reserve = Duration::from_millis(340);

    assert_eq!(
        super::flowcutter_tail::flowcutter_window(
            configured,
            Some(Duration::from_millis(1_500)),
            reserve
        ),
        Duration::from_millis(1_160),
        "the backend is stopped the reserve before the hard deadline",
    );
    assert_eq!(
        super::flowcutter_tail::flowcutter_window(configured, Some(secs(9)), reserve),
        configured - reserve,
        "a window wider than the configured budget is capped by it",
    );
    assert_eq!(
        super::flowcutter_tail::flowcutter_window(
            configured,
            Some(Duration::from_millis(100)),
            reserve
        ),
        Duration::ZERO,
        "a window shorter than the reserve leaves nothing",
    );
    assert_eq!(
        super::flowcutter_tail::flowcutter_window(configured, None, reserve),
        configured,
        "with no hard deadline the configured budget stands",
    );
}

#[test]
fn a_long_flowcutter_window_keeps_at_least_half_of_what_is_left() {
    let configured = secs(30);
    let base = super::config::FLOWCUTTER_CANDIDATE_BASE_WINDOW;

    assert_eq!(
        super::flowcutter_tail::flowcutter_window(configured, Some(secs(29)), secs(28)),
        Duration::from_millis(14_500),
        "an estimate that would take the whole window is capped at half of it",
    );
    assert_eq!(
        super::flowcutter_tail::flowcutter_window(configured, Some(secs(29)), secs(4)),
        secs(25),
        "an estimate below half the window is what it was",
    );
    assert_eq!(
        super::flowcutter_tail::flowcutter_window(base, Some(base), base),
        Duration::ZERO,
        "at the base window the estimate still stands, whatever it leaves",
    );
    assert_eq!(
        super::flowcutter_tail::flowcutter_window(
            secs(1),
            Some(secs(1)),
            Duration::from_millis(900)
        ),
        Duration::from_millis(100),
        "a budget below the base window keeps the whole estimate too",
    );
}

#[test]
fn the_flowcutter_candidate_limits_hold_only_up_to_the_base_window() {
    let base = super::config::FLOWCUTTER_CANDIDATE_BASE_WINDOW;
    let short = [
        Duration::from_millis(50),
        Duration::from_millis(1_160),
        base - Duration::from_millis(1),
        base,
    ];
    for window in short {
        assert_eq!(
            super::flowcutter_tail::flowcutter_candidate_limits(
                window,
                SamplingPatience::Off,
                window
            ),
            (
                Some(super::config::FLOWCUTTER_CANDIDATE_PATIENCE),
                super::config::FLOWCUTTER_CANDIDATE_ITERATIONS
            ),
            "a window of {window:?} is at or below the base window, so nothing moves",
        );
    }

    let long = [
        base + Duration::from_millis(1),
        base + Duration::from_millis(950),
        secs(28),
        secs(297),
    ];
    for window in long {
        assert_eq!(
            super::flowcutter_tail::flowcutter_candidate_limits(
                window,
                SamplingPatience::Off,
                window
            ),
            (None, crate::flowcutter::TIMED_ITERATIONS),
            "over the base window a window of {window:?} is what ends the run",
        );
    }
}

#[test]
fn an_estimate_grows_with_the_rate_the_run_is_actually_going_at() {
    let estimate = Duration::from_millis(340);
    let spent = |elapsed_ms, charged_ms: u64| Spent {
        elapsed: Duration::from_millis(elapsed_ms),
        charged_units: charged_ms * crate::meter::UNITS_PER_MS,
    };

    assert_eq!(
        super::flowcutter_tail::at_observed_rate(estimate, spent(8_000, 2_000)),
        Duration::from_millis(1_360),
        "a run taking four times the modelled work reserves four times as much",
    );
    assert_eq!(
        super::flowcutter_tail::at_observed_rate(estimate, spent(6_000, 8_000)),
        estimate,
        "a run beating the model keeps the estimate; it is never scaled down",
    );
    assert_eq!(
        super::flowcutter_tail::at_observed_rate(estimate, spent(6_000, 0)),
        estimate,
        "with nothing charged there is no rate to read",
    );
}

#[test]
fn relative_fill_admission_uses_the_remaining_budget() {
    let now = crate::meter::now();
    let cost = Duration::from_secs(4);
    assert!(!super::closing::relative_fill_fits(
        cost,
        Some(now + Duration::from_secs(30))
    ));
    assert!(super::closing::relative_fill_fits(
        cost,
        Some(now + Duration::from_secs(300))
    ));
    assert!(!super::closing::relative_fill_fits(cost, Some(now)));
    assert!(!super::closing::relative_fill_fits(cost, None));
}

#[test]
fn final_reinsertion_skips_unbounded_and_expired_runs() {
    let graph = Graph::new(3, [(0, 1), (1, 2)]);
    let tree = TreeDecomposition::new(&graph, [vec![0, 1], vec![1, 2]], [(0, 1)]).unwrap();
    let epoch = Instant::now();
    let _clock = crate::meter::arm(epoch);
    for deadline in [None, Some(epoch)] {
        let mut candidates = CandidateSet::best_only().with_deadline(deadline);
        candidates.push(tree.clone(), ORIGIN);
        super::closing::reinsert_at_end(
            &graph,
            None,
            0,
            PortfolioConfig::standard(),
            &mut candidates,
            &mut super::TraceSink {
                started: epoch,
                sink: &mut |_| panic!("expired or unbounded finisher ran"),
            },
        );
        assert_eq!(candidates.best().unwrap().to_td(), tree.to_td());
    }
}

#[test]
fn final_reinsertion_narrows_a_minimal_triangulation_and_reports_the_winner() {
    let graph = Graph::new(5, (0..2).flat_map(|u| (2..5).map(move |v| (u, v))));
    let tree =
        TreeDecomposition::new(&graph, [vec![0, 2, 3, 4], vec![1, 2, 3, 4]], [(0, 1)]).unwrap();
    let epoch = Instant::now();
    let _clock = crate::meter::arm(epoch);
    let mut candidates = CandidateSet::best_only()
        .reporting_shape(true)
        .with_deadline(Some(epoch + Duration::from_secs(1)));
    candidates.push(tree, ORIGIN);
    let mut trace = Vec::new();
    super::closing::reinsert_at_end(
        &graph,
        None,
        0,
        PortfolioConfig::standard(),
        &mut candidates,
        &mut super::TraceSink {
            started: epoch,
            sink: &mut |event| trace.push(event),
        },
    );
    candidates.best().unwrap().validate(&graph).unwrap();
    assert_eq!(candidates.best().unwrap().treewidth(), 2);
    assert_eq!(trace.len(), 1);
    assert_eq!(trace[0].stage, Stage::Reinserted);
    assert!(matches!(
        trace[0].outcome,
        CandidateOutcome::Produced {
            width: 2,
            best: true,
            shape: Some(_),
            ..
        }
    ));
}

#[test]
fn final_reinsertion_reports_an_unchanged_tree_without_claiming_a_deadline() {
    let graph = Graph::new(3, [(0, 1), (1, 2), (0, 2)]);
    let tree = TreeDecomposition::new(&graph, [vec![0, 1, 2]], []).unwrap();
    let epoch = Instant::now();
    let _clock = crate::meter::arm(epoch);
    for candidates in [CandidateSet::all(1), CandidateSet::best_only()] {
        let mut candidates = candidates
            .reporting_shape(true)
            .with_deadline(Some(epoch + Duration::from_secs(1)));
        candidates.push(tree.clone(), ORIGIN);
        let mut trace = Vec::new();
        super::closing::reinsert_at_end(
            &graph,
            None,
            0,
            PortfolioConfig::standard(),
            &mut candidates,
            &mut super::TraceSink {
                started: epoch,
                sink: &mut |event| trace.push(event),
            },
        );
        assert_eq!(trace.len(), 1);
        assert!(
            matches!(
                trace[0].outcome,
                CandidateOutcome::Produced {
                    width: 2,
                    total_bag_size: 3,
                    shape: Some(_),
                    best: false,
                }
            ),
            "an unchanged completed tree is not a deadline: {:?}",
            trace[0]
        );
        let retained = candidates.into_candidates();
        assert_eq!(retained.len(), 1);
        assert_eq!(retained[0].decomposition.to_td(), tree.to_td());
    }
}

/// A reserve that would put the hard deadline at or before the soft one is not
/// taken, and then the stage that asked for it does not run either. Reading
/// the reserve alone armed it: the deadline had not moved, the stage's own
/// `!expired` check skipped it, and the bag pool that two of the three turn on
/// stayed on for the rest of the run — a quality key per candidate and a clone
/// per improving one, for a search that cannot start.
#[test]
fn a_refused_reserve_does_not_arm_its_stage() {
    let now = crate::meter::now();
    let soft = now + secs(5);
    let hard = now + secs(6);

    // A second of window past the soft deadline: half of it comes out.
    let half = Duration::from_millis(500);
    assert_eq!(
        super::closing::less_reserve(Some(hard), Some(half), Some(soft)),
        (Some(hard - half), true)
    );

    // Two seconds would put the end before the soft deadline, so nothing is
    // taken and nothing is armed.
    assert_eq!(
        super::closing::less_reserve(Some(hard), Some(secs(2)), Some(soft)),
        (Some(hard), false)
    );

    // Nothing to take, and nowhere to take it from. A run with no hard
    // deadline reaches the second of these, and its stages are refused a
    // reserve before this, so both said false before as well.
    assert_eq!(
        super::closing::less_reserve(Some(hard), None, Some(soft)),
        (Some(hard), false)
    );
    assert_eq!(
        super::closing::less_reserve(None, Some(secs(1)), Some(soft)),
        (None, false)
    );
}

#[test]
fn into_candidates_groups_equal_quality_keys_and_preserves_order_and_origins() {
    let graph = Graph::new(4, [(0, 1), (1, 2), (2, 3)]);
    let td_a1 = TreeDecomposition::new(
        &graph,
        [vec![0, 1], vec![1, 2], vec![2, 3]],
        [(0, 1), (1, 2)],
    )
    .unwrap();
    // Same bags and tree as td_a1, listed in reverse order -> identical bag_tree.
    let td_a1_dup = TreeDecomposition::new(
        &graph,
        [vec![3, 2], vec![2, 1], vec![1, 0]],
        [(0, 1), (1, 2)],
    )
    .unwrap();
    // Two distinct trees sharing quality_key (1, 6), one duplicate of the first
    // with reversed bag order, plus unique keys (0, 4) and (3, 4).
    let empty_graph = Graph::new(4, []);
    let td_t1 = TreeDecomposition::new(
        &empty_graph,
        [vec![0, 1], vec![1, 2], vec![2, 3]],
        [(0, 1), (1, 2)],
    )
    .unwrap();
    let td_t1_dup = TreeDecomposition::new(
        &empty_graph,
        [vec![3, 2], vec![2, 1], vec![1, 0]],
        [(0, 1), (1, 2)],
    )
    .unwrap();
    let td_t2 = TreeDecomposition::new(
        &empty_graph,
        [vec![0, 2], vec![1, 2], vec![1, 3]],
        [(0, 1), (1, 2)],
    )
    .unwrap();
    let td_narrow_unique = TreeDecomposition::new(
        &empty_graph,
        [vec![0], vec![1], vec![2], vec![3]],
        [(0, 1), (1, 2), (2, 3)],
    )
    .unwrap();
    let td_wide_unique = TreeDecomposition::new(&empty_graph, [vec![0, 1, 2, 3]], []).unwrap();

    let origin = |seed: u64| CandidateOrigin {
        stage: Stage::Sample,
        seed,
        pass: Pass::Only,
    };

    let mut set = CandidateSet::all(6);
    set.push(td_wide_unique.clone(), origin(1));
    set.push(td_t1.clone(), origin(2));
    set.push(td_t2.clone(), origin(3));
    set.push(td_t1_dup, origin(4));
    set.push(td_narrow_unique.clone(), origin(5));

    let out = set.into_candidates();
    let seeds: Vec<u64> = out.iter().map(|c| c.origin.seed).collect();
    assert_eq!(seeds, vec![5, 2, 3, 1]);
    assert_eq!(out[0].decomposition.quality_key(), (0, 4));
    assert_eq!(out[1].decomposition.quality_key(), (1, 6));
    assert_eq!(out[2].decomposition.quality_key(), (1, 6));
    assert_eq!(out[3].decomposition.quality_key(), (3, 4));

    // Also verify dedup on the connected path graph.
    let mut path_set = CandidateSet::all(2);
    path_set.push(td_a1, origin(10));
    path_set.push(td_a1_dup, origin(20));
    let path_out = path_set.into_candidates();
    assert_eq!(path_out.len(), 1);
    assert_eq!(path_out[0].origin.seed, 10);
}

#[test]
fn drop_bag_pool_releases_the_pool() {
    let mut set =
        CandidateSet::best_only().collecting_bags(crate::decomposition::BagPoolLimits::standard());
    assert!(set.bag_pool().is_some());
    set.drop_bag_pool();
    assert!(set.bag_pool().is_none());
}

#[test]
fn portfolio_config_equality_and_debug_cover_float_fields() {
    let base = PortfolioConfig::standard_with_budget(Duration::from_secs(1));
    assert_eq!(base, base);
    assert_ne!(base, base.with_hedge_reserve(0.25));
    assert_ne!(base, base.with_bipartite_lift(4.0));
    assert_ne!(base, base.without_bipartite_lift());
    assert_ne!(base, base.with_bipartite_lift_rate(200.0));

    // Bit-pattern equality makes Eq reflexive even on NaN and distinguishes -0.0 from 0.0.
    assert_eq!(
        base.with_hedge_reserve(f64::NAN),
        base.with_hedge_reserve(f64::NAN)
    );
    assert_ne!(base.with_hedge_reserve(0.0), base.with_hedge_reserve(-0.0));

    // Debug delegates through the internal float wrapper so formatting stays unchanged.
    let debug = format!("{base:?}");
    assert!(
        !debug.contains("FloatBits"),
        "unexpected wrapper in {debug}"
    );
    assert!(
        debug.contains("hedge_reserve: 0.5"),
        "missing field in {debug}"
    );
}

#[test]
fn runs_flowcutter_candidate_requires_hard_budget_for_minimum_window() {
    assert!(!PortfolioConfig::standard().runs_flowcutter_candidate());
    assert!(
        !PortfolioConfig::standard_with_budget(Duration::from_millis(10))
            .runs_flowcutter_candidate()
    );
    assert!(
        !PortfolioConfig::standard_with_budget(Duration::from_millis(24))
            .runs_flowcutter_candidate()
    );
    assert!(
        PortfolioConfig::standard_with_budget(Duration::from_millis(25))
            .runs_flowcutter_candidate()
    );
    assert!(
        PortfolioConfig::standard_with_budget(Duration::from_millis(10))
            .with_hard_budget(Duration::from_millis(50))
            .runs_flowcutter_candidate()
    );
    assert!(
        !PortfolioConfig::standard_with_budget(Duration::from_millis(10))
            .with_hard_budget(Duration::from_millis(49))
            .runs_flowcutter_candidate()
    );
    assert!(
        PortfolioConfig::standard()
            .with_flowcutter(Duration::from_millis(50))
            .runs_flowcutter_candidate()
    );
    assert!(
        !PortfolioConfig::standard()
            .with_flowcutter(Duration::from_millis(49))
            .runs_flowcutter_candidate()
    );
}

#[test]
fn zero_restart_floor_for_sampling_patience_is_rejected() {
    let config = PortfolioConfig::standard()
        .with_sampling_patience(SamplingPatience::Halving { min_restarts: 0 });
    let message = validate(config).unwrap_err().to_string();
    assert!(
        message.contains("positive") && message.contains("patience"),
        "unexpected message: {message}"
    );
}

#[test]
fn variety_draws_honors_wall_guard() {
    let graph = Graph::new(
        6,
        [
            (0, 1),
            (1, 2),
            (2, 3),
            (3, 4),
            (4, 5),
            (5, 0),
            (0, 3),
            (1, 4),
            (2, 5),
        ],
    );
    let weights = vec![1; 6];
    let mut prebuilt = crate::elimination::engine::prebuild(&graph, None);
    let epoch = Instant::now();
    let _meter = crate::meter::arm(epoch);
    let _wall = crate::deadline::WallGuard::new(Some(epoch));
    let mut set =
        CandidateSet::best_only().collecting_bags(crate::decomposition::BagPoolLimits::standard());
    let window_end = crate::meter::now() + secs(10);
    let before = crate::meter::units_spent();

    super::closing::variety_draws(&mut prebuilt, &weights, 0, &mut set, Some(window_end));

    assert!(
        set.bag_pool().expect("pool present").is_empty(),
        "an expired WallGuard must stop variety_draws before any draw runs"
    );
    assert_eq!(crate::meter::units_spent(), before);
}

#[test]
fn variety_draws_reuses_prebuilt_and_populates_pool() {
    // 6-vertex prism plus a degree-2 chain that prebuild reduces once, so
    // reusing `prebuilt` avoids re-running reductions four times.
    let mut edges = vec![
        (0, 1),
        (1, 2),
        (2, 3),
        (3, 4),
        (4, 5),
        (5, 0),
        (0, 3),
        (1, 4),
        (2, 5),
    ];
    for v in 6..26u32 {
        edges.push((v - 1, v));
    }
    edges.push((25, 0));
    let graph = Graph::new(26, edges);
    let weights = vec![1; 26];
    let epoch = Instant::now();

    let (reused_units, pool_len) = {
        let mut prebuilt = crate::elimination::engine::prebuild(&graph, None);
        let _meter = crate::meter::arm(epoch);
        let mut set = CandidateSet::best_only()
            .collecting_bags(crate::decomposition::BagPoolLimits::standard());
        let window_end = crate::meter::now() + secs(10);
        let start = crate::meter::units_spent();
        super::closing::variety_draws(&mut prebuilt, &weights, 0, &mut set, Some(window_end));
        (
            crate::meter::units_spent() - start,
            set.bag_pool().expect("pool present").len(),
        )
    };

    let fresh_units = {
        let _meter = crate::meter::arm(epoch);
        let start = crate::meter::units_spent();
        for (index, degree_coefficient) in [-6i8, -3, 3, 6].into_iter().enumerate() {
            let _ = crate::elimination::decompose(
                &graph,
                Order::FillDegreeSampled {
                    weights: &weights,
                    degree_coefficient,
                },
                (index as u64) + 1,
                Some(Duration::from_millis(312)),
            )
            .unwrap();
        }
        crate::meter::units_spent() - start
    };

    assert!(pool_len > 0, "variety_draws should populate the bag pool");
    assert!(
        reused_units < fresh_units,
        "reusing prebuilt should spend fewer units than four fresh prebuilds \
         ({reused_units} vs {fresh_units})"
    );
}

#[test]
fn sampled_relative_fill_interleaves_every_eighth_restart_into_relative_fill_pool_slot() {
    let weights = [1; 5];
    let plan = Schedule {
        band: SampleBand {
            width: 3,
            alternate: false,
        },
        ..schedule(17, false, &weights)
    };
    let mut relative_count = 0usize;
    for restart in 0..32u64 {
        let sample = extra_sample(plan, 46 + restart).unwrap();
        assert_eq!(sample.stage, Stage::Sample);
        assert_eq!(sample.seed, sample_seed(17, restart));
        if restart % 8 == 7 {
            relative_count += 1;
            assert_eq!(
                sample.order,
                EngineOrder::RelativeFillSampled { weights: &weights }
            );
            assert_eq!(sample.pool_slot, Stage::RelativeFill.slot());
            let expected_band = if (restart / 8).is_multiple_of(2) {
                0
            } else {
                3
            };
            assert_eq!(sample.band, expected_band, "relative restart {restart}");
        } else {
            assert_eq!(
                sample.order,
                EngineOrder::Public(Order::MinFillSampled { weights: &weights })
            );
            assert_eq!(sample.pool_slot, Stage::Sample.slot());
            assert_eq!(sample.band, 3);
        }
    }
    assert_eq!(relative_count, 4);
}

#[test]
fn bipartite_schedule_keeps_every_ordinary_restart_on_sampled_min_fill() {
    let weights = [1; 5];
    for alternate in [false, true] {
        let band = SampleBand {
            width: 3,
            alternate,
        };
        let plan = Schedule {
            relative_fill_restarts: false,
            band,
            ..schedule(17, false, &weights)
        };
        for restart in 0..32u64 {
            let sample = extra_sample(plan, 46 + restart).unwrap();
            assert_eq!(
                sample.order,
                EngineOrder::Public(Order::MinFillSampled { weights: &weights }),
                "bipartite restart {restart} (alternate={alternate})"
            );
            assert_eq!(sample.stage, Stage::Sample);
            assert_eq!(sample.pool_slot, Stage::Sample.slot());
            assert_eq!(sample.seed, sample_seed(17, restart));
            assert_eq!(sample.band, band.at(restart));
        }
    }
}

/// The `side × side` grid with one diagonal per cell, so every cell holds two
/// triangles and the graph is non-bipartite.
fn triangulated_grid(side: u32) -> Graph {
    let mut edges = Vec::new();
    for row in 0..side {
        for column in 0..side {
            let vertex = row * side + column;
            if column + 1 < side {
                edges.push((vertex, vertex + 1));
            }
            if row + 1 < side {
                edges.push((vertex, vertex + side));
            }
            if row + 1 < side && column + 1 < side {
                edges.push((vertex, vertex + side + 1));
            }
        }
    }
    Graph::new(side * side, edges)
}

/// Incidence graph of the 3-clauses formed by splitting each cell of a
/// `side × side` grid into two triangles: bipartite, with a non-bipartite
/// primal projection (the triangulated grid) that `bipartite_lift` admits.
fn triangulated_grid_incidence(side: u32) -> Graph {
    let num_vars = side * side;
    let mut clauses = Vec::new();
    for row in 0..(side - 1) {
        for column in 0..(side - 1) {
            let tl = row * side + column;
            let tr = tl + 1;
            let bl = tl + side;
            let br = bl + 1;
            clauses.push([tl, tr, br]);
            clauses.push([tl, bl, br]);
        }
    }
    let mut edges = Vec::with_capacity(clauses.len() * 3);
    for (index, clause) in clauses.iter().enumerate() {
        let clause_vertex = num_vars + index as u32;
        for &var in clause {
            edges.push((var, clause_vertex));
        }
    }
    Graph::new(num_vars + clauses.len() as u32, edges)
}

#[test]
fn budgeted_portfolio_pools_relative_fill_before_recombine_and_scales_across_budgets() {
    let graph = triangulated_grid(5);
    assert!(
        !super::bipartite_lift::is_bipartite(&graph),
        "triangulated grid must be non-bipartite"
    );
    let weights = vec![1u32; graph.num_vertices() as usize];
    let epoch = Instant::now();

    // Check both 30 s and 300 s budget-fraction scales (with restart count
    // capped and FlowCutter/merge_loop off so those stages do not burn 300 s of
    // virtual metered budget, while keeping exact 30 s and 300 s carved closing
    // windows, bag-pool stages, and admission gates), both with bipartite_lift
    // enabled (reusing `sides`) and disabled (falling back to `is_bipartite`).
    for with_lift in [false, true] {
        for hard_secs in [30u64, 300] {
            let soft = Duration::from_secs(hard_secs / 2);
            let hard = Duration::from_secs(hard_secs);
            let mut config = PortfolioConfig::standard_with_budget(soft)
                .with_hard_budget(hard)
                .with_sampling_runs(8)
                .with_restarts_to_deadline(false)
                .without_merge_loop();
            if !with_lift {
                config = config.without_bipartite_lift();
            }
            config.flowcutter_budget = None;

            let run_metered = || {
                let _meter = crate::meter::arm(epoch);
                let start = crate::meter::units_spent();
                let mut stages = Vec::new();
                let td = super::decompose_traced(&graph, &weights, 17, config, &mut |event| {
                    stages.push(event.stage);
                })
                .unwrap();
                (td, stages, crate::meter::units_spent() - start)
            };

            let (td_a, stages_a, units_a) = run_metered();
            let (td_b, stages_b, units_b) = run_metered();
            td_a.validate(&graph).unwrap();
            assert_eq!(td_a, td_b, "{hard_secs}s (lift={with_lift}): deterministic");
            assert_eq!(
                stages_a, stages_b,
                "{hard_secs}s (lift={with_lift}): trace deterministic"
            );
            assert_eq!(
                units_a, units_b,
                "{hard_secs}s (lift={with_lift}): meter units deterministic"
            );

            let first_rel = stages_a
                .iter()
                .position(|&s| s == Stage::RelativeFill)
                .expect("sampled relative-fill ran on non-bipartite graph");
            let recombined = stages_a
                .iter()
                .position(|&s| s == Stage::Recombined)
                .expect("recombine ran");
            let locally_merged = stages_a
                .iter()
                .position(|&s| s == Stage::LocallyMerged)
                .expect("local merge ran");
            let last_rel = stages_a
                .iter()
                .rposition(|&s| s == Stage::RelativeFill)
                .expect("terminal relative-fill ran");
            assert!(
                first_rel < recombined,
                "{hard_secs}s (lift={with_lift}): sampled relative-fill must enter BagPool before recombine: {stages_a:?}"
            );
            let pre_recombine_rel = stages_a[..recombined]
                .iter()
                .filter(|&&s| s == Stage::RelativeFill)
                .count();
            assert_eq!(
                pre_recombine_rel, 1,
                "{hard_secs}s (lift={with_lift}): expected one exact pre-diverse relative-fill draw: {stages_a:?}"
            );
            assert!(
                first_rel < locally_merged,
                "{hard_secs}s (lift={with_lift}): sampled relative-fill must enter BagPool before local_merge: {stages_a:?}"
            );
            assert!(
                last_rel > locally_merged,
                "{hard_secs}s (lift={with_lift}): terminal deterministic RelativeFill still runs after local_merge: {stages_a:?}"
            );
        }
    }

    // Full standard_with_budget pipeline (including merge_loop and restarts to
    // deadline) under a short metered budget is repeatable and valid.
    let small = triangulated_grid(4);
    let small_weights = vec![1u32; small.num_vertices() as usize];
    let full = PortfolioConfig::standard_with_budget(Duration::from_millis(50));
    let run_full = || {
        let _meter = crate::meter::arm(epoch);
        let start = crate::meter::units_spent();
        let td = super::decompose(&small, &small_weights, 17, full).unwrap();
        (td, crate::meter::units_spent() - start)
    };
    let (td_a, units_a) = run_full();
    let (td_b, units_b) = run_full();
    td_a.validate(&small).unwrap();
    assert_eq!(td_a, td_b, "full metered portfolio deterministic");
    assert_eq!(units_a, units_b, "full metered units deterministic");
}

#[test]
fn bipartite_graphs_and_bipartite_lift_subruns_skip_sampled_relative_fill() {
    let incidence = triangulated_grid_incidence(5);
    assert!(
        super::bipartite_lift::is_bipartite(&incidence),
        "incidence graph must be bipartite"
    );
    let weights = vec![1u32; incidence.num_vertices() as usize];
    let epoch = Instant::now();

    // Direct elimination on a bipartite graph (both with bipartite_lift off and
    // with bipartite_lift on) runs 0 pre-recombine sampled relative-fill draws,
    // while keeping the terminal deterministic Order::RelativeFill unchanged.
    for with_lift in [false, true] {
        let mut config = PortfolioConfig::standard_with_budget(Duration::from_secs(15))
            .with_hard_budget(Duration::from_secs(30))
            .with_sampling_runs(16)
            .with_restarts_to_deadline(false)
            .without_merge_loop();
        if !with_lift {
            config = config.without_bipartite_lift();
        }
        config.flowcutter_budget = None;

        let _meter = crate::meter::arm(epoch);
        let mut stages = Vec::new();
        let td = super::decompose_traced(&incidence, &weights, 17, config, &mut |event| {
            stages.push(event.stage);
        })
        .unwrap();
        td.validate(&incidence).unwrap();

        if with_lift {
            assert!(
                stages.contains(&Stage::BipartiteLift),
                "expected bipartite lift to run on incidence graph: {stages:?}"
            );
        } else {
            assert!(
                !stages.contains(&Stage::BipartiteLift),
                "bipartite lift was disabled: {stages:?}"
            );
        }
        let recombined = stages
            .iter()
            .position(|&s| s == Stage::Recombined)
            .expect("recombine ran");
        let locally_merged = stages
            .iter()
            .position(|&s| s == Stage::LocallyMerged)
            .expect("local merge ran");
        let pre_recombine_rel = stages[..recombined]
            .iter()
            .filter(|&&s| s == Stage::RelativeFill)
            .count();
        assert_eq!(
            pre_recombine_rel, 0,
            "bipartite direct elimination (lift={with_lift}) must run 0 pre-recombine relative-fill draws: {stages:?}"
        );
        let post_local_merge_rel = stages[locally_merged + 1..]
            .iter()
            .filter(|&&s| s == Stage::RelativeFill)
            .count();
        if !with_lift {
            assert_eq!(
                post_local_merge_rel, 1,
                "terminal deterministic RelativeFill must remain active: {stages:?}"
            );
        }
        assert!(
            stages
                .iter()
                .enumerate()
                .all(|(idx, &s)| s != Stage::RelativeFill || idx > locally_merged),
            "bipartite direct elimination (lift={with_lift}) must not emit Stage::RelativeFill before closing: {stages:?}"
        );
    }

    // Verify `run_bipartite_lift` reports bipartiteness when it colours the
    // graph and `None` when it returns early without colouring.
    {
        let _meter = crate::meter::arm(epoch);
        let tri = triangulated_grid(4);
        let tri_w = vec![1u32; tri.num_vertices() as usize];
        let budgeted = PortfolioConfig::standard_with_budget(Duration::from_millis(200));
        let mut sink = super::TraceSink {
            started: epoch,
            sink: &mut |_| {},
        };
        assert_eq!(
            super::bipartite_lift::run(
                &incidence,
                &weights,
                17,
                super::standard_orders,
                budgeted,
                &mut CandidateSet::best_only(),
                &mut sink,
            )
            .unwrap(),
            Some(true),
            "bipartite lift reports bipartite graphs"
        );
        assert_eq!(
            super::bipartite_lift::run(
                &tri,
                &tri_w,
                17,
                super::standard_orders,
                budgeted,
                &mut CandidateSet::best_only(),
                &mut sink,
            )
            .unwrap(),
            Some(false),
            "bipartite lift reports non-bipartite graphs"
        );
        assert_eq!(
            super::bipartite_lift::run(
                &tri,
                &tri_w,
                17,
                super::standard_orders,
                budgeted.without_bipartite_lift(),
                &mut CandidateSet::best_only(),
                &mut sink,
            )
            .unwrap(),
            None,
            "disabled lift returns None so run_portfolio falls back to is_bipartite"
        );
        assert_eq!(
            super::bipartite_lift::run(
                &tri,
                &tri_w,
                17,
                super::standard_orders,
                PortfolioConfig::standard(),
                &mut CandidateSet::best_only(),
                &mut sink,
            )
            .unwrap(),
            None,
            "unbudgeted run returns None so run_portfolio falls back to is_bipartite"
        );
    }

    // Also verify a plain bipartite grid with bipartite_lift disabled and no
    // soft budget (unbudgeted diverse pass) skips sampled relative-fill, while
    // a non-bipartite graph under the same config runs it.
    let unbudgeted = PortfolioConfig::standard()
        .with_diverse_sampling_runs(4)
        .with_sampling_runs(8)
        .with_hedge(Hedge::Off);
    let plain_grid = grid(5);
    let grid_weights = vec![1u32; plain_grid.num_vertices() as usize];
    let mut grid_stages = Vec::new();
    super::decompose_traced(&plain_grid, &grid_weights, 17, unbudgeted, &mut |event| {
        grid_stages.push(event.stage)
    })
    .unwrap();
    assert!(
        !grid_stages.contains(&Stage::RelativeFill),
        "unbudgeted bipartite graph must skip sampled relative-fill: {grid_stages:?}"
    );
    let tri_grid = triangulated_grid(5);
    let mut tri_stages = Vec::new();
    super::decompose_traced(&tri_grid, &grid_weights, 17, unbudgeted, &mut |event| {
        tri_stages.push(event.stage)
    })
    .unwrap();
    assert!(
        tri_stages.contains(&Stage::RelativeFill),
        "unbudgeted non-bipartite graph must run sampled relative-fill: {tri_stages:?}"
    );

    // Build a non-bipartite primal projection from the bipartite incidence graph.
    let (projected_graph, sub_weights) =
        super::bipartite_lift::project_smaller_side_for_test(&incidence, &weights)
            .expect("clause-side projection has fewer edges than the incidence graph");
    assert!(
        !super::bipartite_lift::is_bipartite(&projected_graph),
        "primal projection of 3-clauses must be non-bipartite"
    );

    // A top-level portfolio call on that non-bipartite graph — both with
    // `bipartite_lift` enabled and with `.without_bipartite_lift()` — keeps
    // sampled relative-fill active.
    for with_lift in [false, true] {
        let mut top = PortfolioConfig::standard_with_budget(Duration::from_secs(3))
            .with_hard_budget(Duration::from_secs(6))
            .with_sampling_runs(16)
            .with_restarts_to_deadline(false)
            .without_merge_loop();
        if !with_lift {
            top = top.without_bipartite_lift();
        }
        top.flowcutter_budget = None;

        let _meter = crate::meter::arm(epoch);
        let mut top_stages = Vec::new();
        let top_td = super::decompose_traced(&projected_graph, &sub_weights, 17, top, &mut |e| {
            top_stages.push(e.stage)
        })
        .unwrap();
        top_td.validate(&projected_graph).unwrap();
        let top_recombined = top_stages
            .iter()
            .position(|&s| s == Stage::Recombined)
            .expect("top-level run on projection ran recombine");
        let top_pre_rel = top_stages[..top_recombined]
            .iter()
            .filter(|&&s| s == Stage::RelativeFill)
            .count();
        assert_eq!(
            top_pre_rel, 1,
            "top-level non-bipartite run (lift={with_lift}) must run sampled relative-fill: {top_stages:?}"
        );
    }

    // Inside `bipartite_lift::run`'s internal projected sub-portfolio, sampled
    // relative-fill is disabled even though the projection is non-bipartite.
    let mut sub = PortfolioConfig::standard_with_budget(Duration::from_secs(3))
        .with_hard_budget(Duration::from_secs(6))
        .with_sampling_runs(16)
        .with_restarts_to_deadline(false)
        .without_bipartite_lift()
        .without_merge_loop();
    sub.flowcutter_budget = None;

    let _meter = crate::meter::arm(epoch);
    let mut sub_stages = Vec::new();
    let sub_td = super::bipartite_lift::run_subrun_for_test(
        &projected_graph,
        &sub_weights,
        17,
        super::standard_orders,
        sub,
        &mut |event| sub_stages.push(event.stage),
    )
    .unwrap()
    .expect("projected sub-portfolio produced a decomposition");
    sub_td.validate(&projected_graph).unwrap();
    let sub_recombined = sub_stages
        .iter()
        .position(|&s| s == Stage::Recombined)
        .expect("projected sub-portfolio ran recombine");
    let sub_locally_merged = sub_stages
        .iter()
        .position(|&s| s == Stage::LocallyMerged)
        .expect("projected sub-portfolio ran local merge");
    let sub_pre_rel = sub_stages[..sub_recombined]
        .iter()
        .filter(|&&s| s == Stage::RelativeFill)
        .count();
    assert_eq!(
        sub_pre_rel, 0,
        "bipartite-lift sub-portfolio must run 0 pre-recombine sampled relative-fill draws: {sub_stages:?}"
    );
    assert!(
        sub_stages.contains(&Stage::Sample),
        "projected sub-portfolio ran sampled restarts: {sub_stages:?}"
    );
    assert!(
        sub_stages
            .iter()
            .enumerate()
            .all(|(idx, &s)| s != Stage::RelativeFill || idx > sub_locally_merged),
        "bipartite-lift sub-portfolio must not emit Stage::RelativeFill before closing: {sub_stages:?}"
    );
}

#[test]
fn extra_sample_handles_alternating_zero_band_and_min_degree_restarts_with_relative_fill() {
    let weights = [1; 5];

    // 1. band.alternate = true: non-relative-fill restarts alternate 0 and width;
    // relative-fill restarts at restart % 8 == 7 alternate 0 and width by relative_index.
    let alt = Schedule {
        band: SampleBand {
            width: 3,
            alternate: true,
        },
        ..schedule(17, false, &weights)
    };
    for restart in 0..32u64 {
        let sample = extra_sample(alt, 46 + restart).unwrap();
        if restart % 8 == 7 {
            assert_eq!(
                sample.order,
                EngineOrder::RelativeFillSampled { weights: &weights }
            );
            assert_eq!(sample.pool_slot, Stage::RelativeFill.slot());
            let expected_band = if (restart / 8).is_multiple_of(2) {
                0
            } else {
                3
            };
            assert_eq!(sample.band, expected_band, "alt relative restart {restart}");
        } else {
            assert_eq!(
                sample.order,
                EngineOrder::Public(Order::MinFillSampled { weights: &weights })
            );
            let expected_band = if restart.is_multiple_of(2) { 0 } else { 3 };
            assert_eq!(sample.band, expected_band, "alt min-fill restart {restart}");
        }
    }

    // 2. band.width = 0: every restart (including relative-fill) draws at band 0.
    let exact = Schedule {
        band: SampleBand {
            width: 0,
            alternate: false,
        },
        ..schedule(17, false, &weights)
    };
    for restart in 0..24u64 {
        let sample = extra_sample(exact, 46 + restart).unwrap();
        assert_eq!(sample.band, 0, "zero-band restart {restart}");
    }

    // 3. min_degree_restarts = true: ignores relative_fill_restarts and emits only MinDegreeSampled.
    let min_deg = Schedule {
        relative_fill_restarts: true,
        ..schedule(17, true, &weights)
    };
    for restart in 0..24u64 {
        let sample = extra_sample(min_deg, restart).unwrap();
        assert_eq!(
            sample.order,
            EngineOrder::Public(Order::MinDegreeSampled { weights: &weights })
        );
        assert_eq!(sample.stage, Stage::MinDegree);
        assert_eq!(sample.pool_slot, Stage::MinDegree.slot());
        assert_eq!(sample.band, 0);
    }
}

#[test]
fn run_relative_fill_samples_respects_expired_deadline_and_pass_label() {
    let graph = triangulated_grid(4);
    let weights = vec![1u32; graph.num_vertices() as usize];
    let config = PortfolioConfig::standard();
    let epoch = Instant::now();

    // Expired restart_deadline runs 0 draws and charges 0 units.
    {
        let _clock = crate::meter::arm(epoch);
        let mut prepared = super::prepare_portfolio_run(
            &graph,
            17,
            config,
            super::Collection::best_only(false),
            6,
        )
        .unwrap();
        let before = crate::meter::units_spent();
        let mut events = Vec::new();
        let mut sink = super::TraceSink {
            started: epoch,
            sink: &mut |e| events.push(e),
        };
        let cost = super::run_relative_fill_samples(
            &weights,
            false,
            Some(epoch),
            None,
            &mut prepared,
            &mut sink,
        );
        assert_eq!(crate::meter::units_spent() - before, 0);
        assert_eq!(cost, Duration::ZERO);
        assert!(events.is_empty());
    }

    // Live deadline reports Pass::Plain when hedged=true and Pass::Only when hedged=false.
    for (hedged, expected_pass) in [(true, Pass::Plain), (false, Pass::Only)] {
        let _clock = crate::meter::arm(epoch);
        let mut prepared = super::prepare_portfolio_run(
            &graph,
            17,
            config,
            super::Collection::best_only(false),
            6,
        )
        .unwrap();
        let mut events = Vec::new();
        let mut sink = super::TraceSink {
            started: epoch,
            sink: &mut |e| events.push(e),
        };
        let _ = super::run_relative_fill_samples(
            &weights,
            hedged,
            Some(epoch + Duration::from_secs(1)),
            None,
            &mut prepared,
            &mut sink,
        );
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].stage, Stage::RelativeFill);
        assert_eq!(events[0].pass, expected_pass);
    }
}

#[test]
fn unbudgeted_standard_non_bipartite_skips_pre_recombine_draw_and_keeps_interleaved_restarts() {
    let graph = triangulated_grid(5);
    let weights = vec![1u32; graph.num_vertices() as usize];
    let config = PortfolioConfig::standard()
        .with_sampling_runs(16)
        .with_hedge(Hedge::Off);

    let mut stages = Vec::new();
    let td = super::decompose_traced(&graph, &weights, 17, config, &mut |e| {
        stages.push(e.stage);
    })
    .unwrap();
    td.validate(&graph).unwrap();
    assert!(
        !stages.contains(&Stage::RelativeFill),
        "unbudgeted standard() without diverse/recombine/local_merge must skip pre-recombine draw: {stages:?}"
    );
    let sample_count = stages.iter().filter(|&&s| s == Stage::Sample).count();
    assert_eq!(
        sample_count, 16,
        "all 16 ordinary restarts (including interleaved relative-fill) trace as Stage::Sample: {stages:?}"
    );
}

#[test]
fn stage_budget_state_subtracts_relative_fill_and_cardinality_costs() {
    let epoch = Instant::now();
    let _clock = crate::meter::arm(epoch);
    let mut state = super::StageBudgetState {
        started: epoch,
        non_plain_cost: Duration::from_millis(40),
        reserve: 0.5,
        restart_deadline: Some(epoch + Duration::from_millis(200)),
        budget: None,
        stage_started: Duration::ZERO,
    };
    let mut events = Vec::new();

    // Elapsed = 100 ms; plain = 100 - 40 = 60 ms; remaining = 100 ms => allowance = 50 ms.
    crate::meter::charge(100 * crate::meter::UNITS_PER_MS);
    {
        let mut sink = super::TraceSink {
            started: epoch,
            sink: &mut |e| events.push(e),
        };
        assert!(state.enter_stage(0, 2, 0, &mut sink));
    }
    assert!(events.is_empty());

    // Stage 0 spends 70 ms (> plain = 60 ms), so projected = min(70, 60) = 60 ms.
    crate::meter::charge(70 * crate::meter::UNITS_PER_MS);
    {
        let mut sink = super::TraceSink {
            started: epoch,
            sink: &mut |e| events.push(e),
        };
        assert!(!state.enter_stage(1, 2, 0, &mut sink));
    }
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].outcome,
        CandidateOutcome::StageSkipped {
            projected: Duration::from_millis(60),
            spent: Duration::from_millis(70),
            allowance: Duration::from_millis(50),
        }
    );
}

#[test]
fn mixed_disconnected_bipartite_and_triangle_graph_is_non_bipartite_and_runs_relative_fill() {
    // 4x4 bipartite grid (0..16) plus a disjoint triangle (16, 17, 18).
    let mut edges = grid(4).edges().to_vec();
    edges.extend([(16, 17), (17, 18), (16, 18)]);
    let graph = Graph::new(19, edges);
    assert!(!super::bipartite_lift::is_bipartite(&graph));

    let weights = vec![1u32; graph.num_vertices() as usize];
    let epoch = Instant::now();
    let _clock = crate::meter::arm(epoch);
    let mut config = PortfolioConfig::standard_with_budget(Duration::from_secs(2))
        .with_hard_budget(Duration::from_secs(4))
        .with_sampling_runs(8)
        .with_restarts_to_deadline(false)
        .without_merge_loop();
    config.flowcutter_budget = None;

    let mut stages = Vec::new();
    let td = super::decompose_traced(&graph, &weights, 17, config, &mut |e| {
        stages.push(e.stage);
    })
    .unwrap();
    td.validate(&graph).unwrap();
    assert!(
        !stages.contains(&Stage::BipartiteLift),
        "odd cycle in second component must suppress bipartite lift: {stages:?}"
    );
    let recombined = stages
        .iter()
        .position(|&s| s == Stage::Recombined)
        .expect("recombine ran");
    let pre_rel = stages[..recombined]
        .iter()
        .filter(|&&s| s == Stage::RelativeFill)
        .count();
    assert_eq!(
        pre_rel, 1,
        "mixed disconnected non-bipartite graph must run pre-recombine sampled relative-fill: {stages:?}"
    );
}
