//! Carves closing-stage reserves off the hard window and runs post-elimination
//! refinement (minimalization, bag-pool recombination, merge loop, local merge,
//! terminal relative-fill, and final vertex reinsertion with post-reinsertion
//! merge).
//!
//! Hides window carving, closing residual admission, variety draws, and
//! reinsertion reconciliation behind [`ClosingWindows`], [`run_closing_stages`],
//! and [`reinsert_at_end`].

use std::cell::OnceCell;
use std::time::{Duration, Instant};

use crate::deadline::{expired, remaining};
use crate::decomposition;
use crate::elimination::Order;
use crate::elimination::engine;
use crate::elimination::execution::ElimStop;
use crate::{Error, Graph, TreeDecomposition};

use super::candidates::CandidateSet;
use super::config::{
    MIN_RECOMBINATION_RESERVE, PortfolioConfig, RECOMBINATION_PASSES, RECOMBINATION_RATE_PER_MS,
    RECOMBINATION_WINDOW_SHARE, REINSERTION_WINDOW_SHARE, VARIETY_SLOT,
};
use super::flowcutter_tail::run_trailing_flowcutter;
use super::residual::{
    ResidualProjection, project_to_residual, residual_surgery_cost, residual_vertex_count,
    stitch_prefix_back,
};
use super::trace::{CandidateOrigin, CandidateOutcome, Pass, Stage};
use super::{Collection, InitialOrdersResult, PreparedPortfolio, TraceSink};

/// Golden-ratio stride separating post-reinsertion merge rounds from the base
/// portfolio seed and from each other.
const POST_REINSERT_MERGE_SEED_STRIDE: u64 = 0x9e37_79b9_7f4a_7c15;

/// The deadlines carved off the end of the portfolio's hard window for the
/// closing refinement stages.
#[derive(Clone, Copy)]
pub(super) struct ClosingWindows {
    pub(super) hard_deadline: Option<Instant>,
    pub(super) recombine: bool,
    pub(super) recombine_end: Option<Instant>,
    pub(super) merge: bool,
    pub(super) merge_end: Option<Instant>,
    pub(super) local_merge: bool,
    pub(super) pooled_end: Option<Instant>,
}

impl ClosingWindows {
    pub(super) fn carve(
        graph: &Graph,
        prebuilt: &engine::Prebuilt,
        started: Instant,
        config: PortfolioConfig,
        collection: Collection,
        soft_deadline: Option<Instant>,
        window_end: Option<Instant>,
    ) -> Self {
        // The vertex reinsertion runs after everything and starts from the
        // answer everything left, so its share comes off the very end; the
        // stages before it see the window end that much earlier. Size its
        // admission against the preprocessed residual when reductions shrank
        // the graph to a proper non-empty core.
        let reinsertion_vertices = residual_vertex_count(graph, prebuilt);
        let reinsertion_share = (config.vertex_reinsertion && collection.reinserts_after)
            .then(|| reinsertion_reserve(reinsertion_vertices, started, window_end))
            .flatten();
        let (pooled_end, _) = less_reserve(window_end, reinsertion_share, soft_deadline);
        // The local re-triangulation stage runs last of the pooled stages and
        // reads the answer of the two before it, so its share comes off that
        // end first; the merge loop takes its share from what is left, and the
        // recombination stage from what that leaves.
        let (merge_end, local_merge) = carve(
            graph,
            started,
            config.local_merge,
            pooled_end,
            soft_deadline,
        );
        let (recombine_end, merge) =
            carve(graph, started, config.merge_loop, merge_end, soft_deadline);
        let (hard_deadline, recombine) = carve(
            graph,
            started,
            config.recombination,
            recombine_end,
            soft_deadline,
        );
        Self {
            hard_deadline,
            recombine,
            recombine_end,
            merge,
            merge_end,
            local_merge,
            pooled_end,
        }
    }
}

/// Runs the trailing FlowCutter candidate and the closing triangulation-refinement,
/// recombination, merge, local-merge, and relative-fill stages in their carved windows.
pub(super) fn run_closing_stages(
    graph: &Graph,
    weights: &[u32],
    initial: &InitialOrdersResult,
    prepared: &mut PreparedPortfolio,
    trace: &mut TraceSink<'_>,
) -> Result<(), Error> {
    let seed = prepared.seed;
    let config = prepared.config;
    run_trailing_flowcutter(graph, initial.hard_deadline_tripped, prepared, trace)?;
    let ClosingWindows {
        hard_deadline,
        recombine,
        recombine_end,
        merge,
        merge_end,
        local_merge,
        pooled_end,
    } = prepared.closing;
    run_minimalize_stage(
        graph,
        &prepared.prebuilt,
        seed,
        config.triangulation_refinement,
        hard_deadline,
        &mut prepared.candidates,
        trace,
    );
    if recombine && !expired(recombine_end) {
        run_recombine_stage(graph, weights, recombine_end, prepared, trace);
    }
    if merge && !expired(merge_end) {
        run_merge_stage(graph, merge_end, prepared, trace);
    }
    if local_merge && !expired(pooled_end) {
        run_local_merge_stage(graph, pooled_end, prepared, trace);
    }
    // No stage after `local_merge` reads the bag pool, so drop it before
    // `RelativeFill` and final reinsertion push their candidates.
    prepared.candidates.drop_bag_pool();
    run_terminal_relative_fill(initial.fill_pass_cost, pooled_end, prepared, trace);
    Ok(())
}

fn run_recombine_stage(
    graph: &Graph,
    weights: &[u32],
    recombine_end: Option<Instant>,
    prepared: &mut PreparedPortfolio,
    trace: &mut TraceSink<'_>,
) {
    let seed = prepared.seed;
    variety_draws(
        &mut prepared.prebuilt,
        weights,
        seed,
        &mut prepared.candidates,
        recombine_end,
    );
    let found = prepared
        .candidates
        .bag_pool()
        .and_then(|pool| decomposition::recombine(pool, graph, recombine_end));
    let before = prepared
        .candidates
        .best()
        .map(TreeDecomposition::quality_key)
        .expect("a candidate has produced a decomposition");
    // Nothing comes back where the pool was empty, the search ran past its
    // share, or it would have held more than its cap allows.
    close_stage(
        &mut prepared.candidates,
        trace,
        seed,
        Stage::Recombined,
        before,
        found,
    );
}

fn run_merge_stage(
    graph: &Graph,
    merge_end: Option<Instant>,
    prepared: &mut PreparedPortfolio,
    trace: &mut TraceSink<'_>,
) {
    let seed = prepared.seed;
    let start = prepared
        .candidates
        .best()
        .expect("a candidate has produced a decomposition");
    let before = start.quality_key();
    let found = decomposition::merge_loop(
        graph,
        Some(start),
        seed,
        decomposition::BagPoolLimits::standard(),
        merge_end,
    );
    close_stage(
        &mut prepared.candidates,
        trace,
        seed,
        Stage::Merged,
        before,
        found,
    );
}

fn run_local_merge_stage(
    graph: &Graph,
    pooled_end: Option<Instant>,
    prepared: &mut PreparedPortfolio,
    trace: &mut TraceSink<'_>,
) {
    let seed = prepared.seed;
    let start = prepared
        .candidates
        .best()
        .expect("a candidate has produced a decomposition");
    let before = start.quality_key();
    let found = prepared
        .candidates
        .bag_pool()
        .and_then(|pool| decomposition::local_merge(pool, graph, start, seed, pooled_end));
    prepared.candidates.drop_bag_pool();
    close_stage(
        &mut prepared.candidates,
        trace,
        seed,
        Stage::LocallyMerged,
        before,
        found,
    );
}

fn run_terminal_relative_fill(
    fill_pass_cost: Option<Duration>,
    pooled_end: Option<Instant>,
    prepared: &mut PreparedPortfolio,
    trace: &mut TraceSink<'_>,
) {
    if prepared.prebuilt.num_active() == 0
        || !fill_pass_cost.is_some_and(|cost| relative_fill_fits(cost, pooled_end))
    {
        return;
    }
    let seed = prepared.seed;
    let run = engine::run_order_prebuilt(
        &mut prepared.prebuilt,
        engine::RunSpec {
            order: Order::RelativeFill.into(),
            seed,
            sample_band: 0,
            update_order_ties: false,
            stop: ElimStop {
                soft_deadline: None,
                hard_deadline: pooled_end,
                width_bound: prepared.candidates.best_width(),
            },
            complete_on_deadline: false,
            setup_deadline: pooled_end,
        },
    );
    let origin = CandidateOrigin {
        stage: Stage::RelativeFill,
        seed,
        pass: Pass::Only,
    };
    let (outcome, _) = prepared.candidates.record_elimination(run, origin);
    trace.report(origin, outcome);
}

pub(super) fn relative_fill_fits(cost: Duration, deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|end| {
        !expired(Some(end)) && cost <= end.saturating_duration_since(crate::meter::now()) / 8
    })
}

/// Record what a closing stage produced and trace the pass. The set keeps the
/// decomposition only where it beats what the run already had; the trace
/// reports the pass either way, so a caller can see what a stage cost on a
/// graph where it changed nothing.
fn close_stage(
    candidates: &mut CandidateSet,
    trace: &mut TraceSink<'_>,
    seed: u64,
    stage: Stage,
    before: (u32, usize),
    produced: Option<TreeDecomposition>,
) {
    let outcome = candidates.record_stage(stage, seed, before, produced);
    trace.report(
        CandidateOrigin {
            stage,
            seed,
            pass: Pass::Only,
        },
        outcome,
    );
}

/// One stage's share taken off `end`: the deadline every stage before it sees,
/// and whether this one runs. A stage its gate refuses, or whose search does
/// not fit a share of the window, takes nothing and does not run.
fn carve(
    graph: &Graph,
    started: Instant,
    gate: Option<u32>,
    end: Option<Instant>,
    soft: Option<Instant>,
) -> (Option<Instant>, bool) {
    let share = stage_gate(graph, gate, end)
        .then(|| stage_reserve(graph, started, end))
        .flatten();
    less_reserve(end, share, soft)
}

/// `end` less `reserve`, and whether the subtraction happened.
///
/// A reserve that would put the hard deadline at or before the soft one is not
/// taken: the stages before it would then have no window of their own. A
/// caller that reads only its own `Some(reserve)` to decide whether its stage
/// runs then arms a stage whose deadline never moved — and one of the four
/// arms the bag pool, which costs a quality key per candidate and a clone per
/// improving one, for a search that cannot start.
pub(super) fn less_reserve(
    end: Option<Instant>,
    reserve: Option<Duration>,
    soft_deadline: Option<Instant>,
) -> (Option<Instant>, bool) {
    let taken = match (end, reserve) {
        (Some(end), Some(reserve)) => end
            .checked_sub(reserve)
            .filter(|earlier| soft_deadline.is_none_or(|soft| *earlier > soft)),
        _ => None,
    };
    (taken.or(end), taken.is_some())
}

/// The share of the window the final vertex reinsertion is given: its share
/// outright, where the graph (or its preprocessed residual) is small enough for
/// it to matter. A rebuild's search scans every vertex once per step, `n²`
/// units, so a share that would not hold 8 such searches (64 in the whole
/// window) is not taken from the stages before it; on a tight window the
/// reserve would reach the soft deadline and nothing moves.
pub(super) fn reinsertion_reserve(
    vertices: u32,
    started: Instant,
    window_end: Option<Instant>,
) -> Option<Duration> {
    let window = window_end?.saturating_duration_since(started);
    let share = window / REINSERTION_WINDOW_SHARE;
    let vertices = u64::from(vertices);
    let copies = Duration::from_millis(crate::meter::milliseconds_for_units(
        vertices.saturating_mul(vertices),
    ));
    (copies <= share / REINSERTION_WINDOW_SHARE).then_some(share)
}

/// Whether `candidate` strictly improves on `best` in `(treewidth, exact_bag_mass)`
/// after subsumed-bag compaction, avoiding cloning and compacting `best`
/// whenever the widths differ.
fn beats_compacted_best(
    candidate: &TreeDecomposition,
    best: &TreeDecomposition,
    best_quality: &OnceCell<(u32, usize, Vec<u64>)>,
) -> bool {
    match candidate.treewidth().cmp(&best.treewidth()) {
        std::cmp::Ordering::Less => true,
        std::cmp::Ordering::Greater => false,
        std::cmp::Ordering::Equal => {
            let incumbent = best_quality.get_or_init(|| {
                let best_compacted = decomposition::vertex_rebuild::compact(best.clone());
                decomposition::vertex_rebuild::quality(&best_compacted)
            });
            decomposition::vertex_rebuild::quality(candidate) < *incumbent
        }
    }
}

struct AdmittedResidual {
    projection: ResidualProjection,
    inner_deadline: Option<Instant>,
}

/// Admit residual-graph closing surgery when preprocessing left a proper
/// non-empty core within `max_active` and the estimated surgery cost fits
/// inside `deadline`, then project `best` onto the residual and carve the
/// stitching reserve from `deadline`.
fn admit_residual_closing(
    best: &TreeDecomposition,
    prebuilt: &engine::Prebuilt,
    graph: &Graph,
    max_active: usize,
    deadline: Option<Instant>,
    require_quadratic_headroom: bool,
) -> Option<AdmittedResidual> {
    let raw_n = graph.num_vertices() as usize;
    let active = prebuilt.num_active();
    if active == 0
        || active >= raw_n
        || active > max_active
        || !decomposition::completion_fits(active)
    {
        return None;
    }
    let surgery = residual_surgery_cost(best, prebuilt, graph);
    let fits = deadline.is_none_or(|d| {
        let rem = remaining(d);
        if surgery > rem / 4 {
            return false;
        }
        if !require_quadratic_headroom {
            return true;
        }
        let active_sq = Duration::from_millis(crate::meter::milliseconds_for_units(
            (active as u64).saturating_mul(active as u64),
        ));
        surgery.saturating_add(active_sq) < rem
    });
    if !fits {
        return None;
    }
    let projection = project_to_residual(best, prebuilt, graph)?;
    let inner_deadline = deadline.map(|d| {
        let stitch_reserve = (surgery / 2).min(remaining(d) / 4);
        d.checked_sub(stitch_reserve).unwrap_or(d)
    });
    Some(AdmittedResidual {
        projection,
        inner_deadline,
    })
}

/// Drop fill edges the winner's bags do not need, rebuilding the decomposition
/// on a minimal triangulation of the preprocessed residual when the winner
/// projects cleanly onto it within budget and falling back to the raw graph
/// otherwise.
///
/// The vertex gate and expired-deadline check run before any copy or
/// projection. On the residual path, projection and stitching cost are priced
/// against the remaining window, and half of that estimate (capped at a quarter
/// of the remaining window) is held back from the inner minimalization deadline
/// for prefix stitching.
pub(super) fn run_minimalize_stage(
    graph: &Graph,
    prebuilt: &engine::Prebuilt,
    seed: u64,
    gate: Option<u32>,
    hard_deadline: Option<Instant>,
    candidates: &mut CandidateSet,
    trace: &mut TraceSink<'_>,
) {
    let Some(gate) = gate else {
        return;
    };
    if expired(hard_deadline) || residual_vertex_count(graph, prebuilt) > gate {
        return;
    }
    let Some(best) = candidates.best() else {
        return;
    };
    let origin = CandidateOrigin {
        stage: Stage::Minimalized,
        seed,
        pass: Pass::Only,
    };
    if let Some(admitted) =
        admit_residual_closing(best, prebuilt, graph, gate as usize, hard_deadline, true)
    {
        let projected = admitted.projection;
        let min_deadline = admitted.inner_deadline;
        if projected.graph.num_vertices() <= gate
            && decomposition::minimalize_fits(
                &projected.decomposition,
                &projected.graph,
                min_deadline,
            )
        {
            let before = best.quality_key();
            let res_before = projected.decomposition.quality_key();
            let minimalized_res = decomposition::minimalize_at(
                projected.decomposition,
                &projected.graph,
                min_deadline,
            );
            let improved = if minimalized_res.quality_key() < res_before {
                let stitched = stitch_prefix_back(minimalized_res, prebuilt, graph);
                let best_quality = OnceCell::new();
                beats_compacted_best(&stitched, best, &best_quality).then_some(stitched)
            } else {
                None
            };
            if let Some(stitched) = improved {
                close_stage(
                    candidates,
                    trace,
                    seed,
                    Stage::Minimalized,
                    before,
                    Some(stitched),
                );
            } else {
                let outcome = candidates.report_unchanged(best);
                trace.report(origin, outcome);
            }
        }
    } else if graph.num_vertices() <= gate
        && decomposition::minimalize_fits(best, graph, hard_deadline)
    {
        let before = best.quality_key();
        let best_owned = best.clone();
        let minimalized = decomposition::minimalize_at(best_owned, graph, hard_deadline);
        close_stage(
            candidates,
            trace,
            seed,
            Stage::Minimalized,
            before,
            Some(minimalized),
        );
    }
}

/// Whether a stage that takes a share off the end of the window runs on this
/// graph: it needs a hard window to take a share of, and `gate` bounds the
/// traversals its search costs.
fn stage_gate(graph: &Graph, gate: Option<u32>, window_end: Option<Instant>) -> bool {
    gate.is_some_and(|gate| graph.num_vertices() <= gate) && window_end.is_some()
}

/// What such a stage is given: what one run of its search is estimated to cost
/// on this graph, or nothing at all where that is more than a share of the
/// window.
fn stage_reserve(graph: &Graph, started: Instant, window_end: Option<Instant>) -> Option<Duration> {
    let window = window_end?.saturating_duration_since(started);
    let estimate = search_cost(graph);
    (estimate <= window / RECOMBINATION_WINDOW_SHARE).then_some(estimate)
}

/// Sampled eliminations run only to feed the recombination pool.
pub(super) fn variety_draws(
    prebuilt: &mut engine::Prebuilt,
    weights: &[u32],
    seed: u64,
    candidates: &mut CandidateSet,
    window_end: Option<Instant>,
) {
    const COEFFICIENTS: [i8; 4] = [-6, -3, 3, 6];
    let Some(window_end) = window_end else {
        return;
    };
    let share = remaining(window_end) / 4;
    let stop = crate::meter::now() + share;
    let each = share / (COEFFICIENTS.len() as u32 * 2);
    for (index, degree_coefficient) in COEFFICIENTS.into_iter().enumerate() {
        if expired(Some(stop)) {
            return;
        }
        let Ok(deadlines) =
            crate::deadline::staged(crate::meter::now(), Some(each), None, "elimination")
        else {
            return;
        };
        let order = Order::FillDegreeSampled {
            weights,
            degree_coefficient,
        };
        let drawn = match engine::run_order_prebuilt(
            prebuilt,
            engine::RunSpec {
                order: order.into(),
                seed: seed.wrapping_add(index as u64 + 1),
                sample_band: 0,
                update_order_ties: false,
                stop: ElimStop {
                    soft_deadline: deadlines.soft,
                    hard_deadline: deadlines.hard,
                    width_bound: None,
                },
                complete_on_deadline: true,
                setup_deadline: None,
            },
        ) {
            engine::OrderRun::Completed(tree) | engine::OrderRun::CompletedAtDeadline(_, tree) => {
                tree
            }
            engine::OrderRun::DeadlineAborted(_) | engine::OrderRun::WidthAborted => return,
        };
        let Some(pool) = candidates.bag_pool_mut() else {
            return;
        };
        pool.absorb(&drawn, VARIETY_SLOT + index as u32);
    }
}

/// What the programme's search over a full pool is estimated to cost on this
/// graph.
fn search_cost(graph: &Graph) -> Duration {
    let limits = decomposition::BagPoolLimits::standard();
    let bags = (graph.num_vertices() as u64)
        .saturating_mul(limits.slots() as u64)
        .min(limits.bags() as u64);
    let milliseconds = bags
        .saturating_mul(graph.num_vertices() as u64 + graph.edges().len() as u64)
        .saturating_mul(RECOMBINATION_PASSES)
        / RECOMBINATION_RATE_PER_MS;
    Duration::from_millis(milliseconds).max(MIN_RECOMBINATION_RESERVE)
}

/// Whether the post-reinsertion merge tail may run on `work_graph`: patience
/// must be off, the merge loop gate must admit `work_graph`, the initial
/// vertex reinsertion must have exhausted, and enough idle time must remain
/// for a merge search.
fn can_run_post_reinsert_merge(
    work_graph: &Graph,
    stop: decomposition::vertex_rebuild::Stop,
    config: PortfolioConfig,
    deadline: Instant,
) -> bool {
    config.sampling_patience.is_off()
        && stop == decomposition::vertex_rebuild::Stop::Exhausted
        && config
            .merge_loop
            .is_some_and(|gate| work_graph.num_vertices() <= gate)
        && !expired(Some(deadline))
        && remaining(deadline) >= search_cost(work_graph)
}

/// Alternate bounded `merge_loop` bursts with `vertex_rebuild` polishing on
/// `work_graph` during unused post-reinsertion time.
///
/// Accepts a round only on strict `(treewidth, exact_bag_mass)` improvement
/// and stops as soon as a burst does not strictly improve, or when the
/// polishing pass hits its deadline.
pub(super) fn post_reinsert_merge_loop(
    work_graph: &Graph,
    initial: TreeDecomposition,
    initial_stop: decomposition::vertex_rebuild::Stop,
    seed: u64,
    config: PortfolioConfig,
    deadline: Instant,
) -> (TreeDecomposition, u64) {
    if !can_run_post_reinsert_merge(work_graph, initial_stop, config, deadline) {
        return (initial, 0);
    }
    let min_remaining = search_cost(work_graph);
    let mut current = initial;
    let mut current_quality = decomposition::vertex_rebuild::quality(&current);
    let mut round = 0u64;
    while !expired(Some(deadline)) && remaining(deadline) >= min_remaining {
        let burst_end = crate::meter::now() + remaining(deadline) / 2;
        let round_seed =
            seed.wrapping_add(POST_REINSERT_MERGE_SEED_STRIDE.wrapping_mul(round.wrapping_add(1)));
        let Some(merged) = decomposition::merge_loop(
            work_graph,
            Some(&current),
            round_seed,
            decomposition::BagPoolLimits::standard(),
            Some(burst_end),
        ) else {
            break;
        };
        if merged.treewidth() > current.treewidth() {
            break;
        }
        let (polished, _polish_stats, polish_stop) =
            decomposition::vertex_rebuild::improve_trusted_with_stop(work_graph, &merged, deadline);
        let polished_quality = decomposition::vertex_rebuild::quality(&polished);
        if polished_quality < current_quality {
            current = polished;
            current_quality = polished_quality;
            round += 1;
            if polish_stop != decomposition::vertex_rebuild::Stop::Exhausted {
                break;
            }
        } else {
            break;
        }
    }
    (current, round)
}

pub(super) struct ReinsertResult {
    pub(super) found: TreeDecomposition,
    pub(super) saved_initial: Option<TreeDecomposition>,
    pub(super) improved: usize,
    pub(super) merge_rounds: u64,
}

fn run_reinsert_and_merge(
    work_graph: &Graph,
    start: &TreeDecomposition,
    seed: u64,
    config: PortfolioConfig,
    deadline: Instant,
) -> ReinsertResult {
    let (initial, stats, stop) =
        decomposition::vertex_rebuild::improve_trusted_with_stop(work_graph, start, deadline);
    let saved_initial = (stats.improved > 0
        && can_run_post_reinsert_merge(work_graph, stop, config, deadline))
    .then(|| initial.clone());
    let (found, merge_rounds) =
        post_reinsert_merge_loop(work_graph, initial, stop, seed, config, deadline);
    ReinsertResult {
        found,
        saved_initial,
        improved: stats.improved,
        merge_rounds,
    }
}

pub(super) fn select_residual_reinsert(
    graph: &Graph,
    prebuilt: &engine::Prebuilt,
    origin: CandidateOrigin,
    result: ReinsertResult,
    candidates: &mut CandidateSet,
) -> CandidateOutcome {
    let best = candidates.best().expect("the portfolio produced a tree");
    let best_key = candidates
        .best_quality_key()
        .expect("the portfolio produced a tree");
    if result.improved == 0 && result.merge_rounds == 0 {
        return candidates.report_unchanged(best);
    }
    let best_quality = OnceCell::new();
    let stitched = stitch_prefix_back(result.found, prebuilt, graph);
    if result.merge_rounds > 0 {
        let merged_wins = stitched.quality_key() < best_key
            && beats_compacted_best(&stitched, best, &best_quality);
        let initial_stitched = result
            .saved_initial
            .map(|initial_res| stitch_prefix_back(initial_res, prebuilt, graph));
        let initial_beats_best = initial_stitched
            .as_ref()
            .is_some_and(|td| beats_compacted_best(td, best, &best_quality));
        let initial_wins = initial_beats_best
            && initial_stitched
                .as_ref()
                .is_some_and(|td| td.quality_key() < best_key);
        match (merged_wins, initial_wins, initial_stitched) {
            (true, true, Some(initial_td)) => {
                if decomposition::vertex_rebuild::quality(&stitched)
                    < decomposition::vertex_rebuild::quality(&initial_td)
                {
                    candidates.push(stitched, origin)
                } else {
                    candidates.push(initial_td, origin)
                }
            }
            (true, _, _) => candidates.push(stitched, origin),
            (false, _, Some(initial_td)) if initial_beats_best => {
                candidates.push(initial_td, origin)
            }
            _ => candidates.report_unchanged(best),
        }
    } else if beats_compacted_best(&stitched, best, &best_quality) {
        candidates.push(stitched, origin)
    } else {
        candidates.report_unchanged(best)
    }
}

pub(super) fn select_raw_reinsert(
    origin: CandidateOrigin,
    result: ReinsertResult,
    candidates: &mut CandidateSet,
) -> CandidateOutcome {
    let best = candidates.best().expect("the portfolio produced a tree");
    let best_key = candidates
        .best_quality_key()
        .expect("the portfolio produced a tree");
    if result.merge_rounds > 0 {
        let best_quality = OnceCell::new();
        if result.found.quality_key() < best_key
            && beats_compacted_best(&result.found, best, &best_quality)
        {
            candidates.push(result.found, origin)
        } else if let Some(initial) = result.saved_initial {
            candidates.push(initial, origin)
        } else {
            candidates.report_unchanged(best)
        }
    } else if result.improved > 0 {
        candidates.push(result.found, origin)
    } else {
        candidates.report_unchanged(&result.found)
    }
}

pub(super) fn reinsert_at_end(
    graph: &Graph,
    prebuilt: Option<&engine::Prebuilt>,
    seed: u64,
    config: PortfolioConfig,
    candidates: &mut CandidateSet,
    trace: &mut TraceSink<'_>,
) {
    let Some(deadline) = candidates.deadline().filter(|end| !expired(Some(*end))) else {
        return;
    };
    let best = candidates.best().expect("the portfolio produced a tree");
    let origin = CandidateOrigin {
        stage: Stage::Reinserted,
        seed,
        pass: Pass::Only,
    };
    let raw_n = graph.num_vertices() as usize;
    let admitted = prebuilt.and_then(|pb| {
        admit_residual_closing(best, pb, graph, usize::MAX, Some(deadline), false)
            .map(|res| (pb, res))
    });
    let outcome = if let Some((prebuilt, admitted)) = admitted {
        let inner_deadline = admitted
            .inner_deadline
            .expect("deadline was passed as Some");
        let result = run_reinsert_and_merge(
            &admitted.projection.graph,
            &admitted.projection.decomposition,
            seed,
            config,
            inner_deadline,
        );
        select_residual_reinsert(graph, prebuilt, origin, result, candidates)
    } else {
        // Compaction never lowers the maximum bag size, so `(tw + 1)^2` is a
        // sound lower bound on the compacted `bag_squares` setup check inside
        // `vertex_rebuild::Session::advance_inner`. Rejecting here avoids
        // cloning and compacting a large decomposition that setup will decline.
        let max_bag = u64::from(best.treewidth()).saturating_add(1);
        let min_setup = Duration::from_millis(crate::meter::milliseconds_for_units(
            max_bag.saturating_mul(max_bag),
        ));
        if !decomposition::completion_fits(raw_n) || min_setup > remaining(deadline) / 8 {
            candidates.report_unchanged(best)
        } else {
            let result = run_reinsert_and_merge(graph, best, seed, config, deadline);
            select_raw_reinsert(origin, result, candidates)
        }
    };
    trace.report(origin, outcome);
}
