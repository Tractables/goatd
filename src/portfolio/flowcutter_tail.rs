//! Sizes, admits, and runs the trailing FlowCutter candidate against the hard
//! deadline and observed work rate.
//!
//! Hides restart-reserve scaling, base-window switching, and patience caps
//! behind [`flowcutter_declines_second_stage`], [`admitted_flowcutter_reserve`],
//! and [`run_trailing_flowcutter`].

use std::time::{Duration, Instant};

use crate::deadline::expired;
use crate::flowcutter::{Budget, decompose as flowcutter_decompose};
use crate::{Error, Graph, TreeDecomposition};

use super::config::{
    FLOWCUTTER_CANDIDATE_BASE_WINDOW, FLOWCUTTER_CANDIDATE_ITERATIONS,
    FLOWCUTTER_CANDIDATE_PATIENCE, FLOWCUTTER_RESERVE, MIN_FLOWCUTTER_CANDIDATE_MS,
    PortfolioConfig, SamplingPatience,
};
use super::trace::{CandidateOrigin, CandidateOutcome, Pass, Stage};
use super::{PreparedPortfolio, TraceSink};

/// Restarts kept back at the end of the hard window for the trailing FlowCutter
/// candidate to stop in and hand its result back. See `flowcutter_candidate`.
const RESERVE_RESTARTS: u32 = 2;

/// The window the trailing FlowCutter candidate is given.
///
/// `left` is what the hard deadline still has, and `None` on a run without one.
/// Against a hard deadline the window stops `reserve` short of it, so the run
/// ends inside the time the portfolio actually has. Without a hard deadline
/// there is nothing to end inside and the configured budget stands.
///
/// `reserve` is an estimate of two restarts at the rate the run has been going,
/// and what happens to it depends on how long the window is:
///
/// * At [`FLOWCUTTER_CANDIDATE_BASE_WINDOW`] and below it comes off whole. On a
///   graph whose restarts are expensive that is the whole window, and the
///   candidate is declined.
/// * Over that window the reserve is capped at half of it, so the same graph
///   gets a candidate on half the window rather than none, and that is the graph
///   FlowCutter is worth the most on. Half is still a full window of overshoot:
///   a run given the first half that comes back one restart late is inside the
///   hard deadline as long as that restart is no longer than the window itself.
///
/// On either side of that switch a candidate the window leaves no room for is
/// declined, and above the full-schedule size the window it declines goes to the
/// elimination candidates: [`flowcutter_declines_second_stage`] puts the same
/// question to this function before the schedule is fixed, so it reads the
/// capped reserve on a long window as the candidate itself will.
pub(super) fn flowcutter_window(
    configured_budget: Duration,
    left: Option<Duration>,
    reserve: Duration,
) -> Duration {
    match left {
        Some(left) => {
            let window = left.min(configured_budget);
            let reserve = if window > FLOWCUTTER_CANDIDATE_BASE_WINDOW {
                reserve.min(window / 2)
            } else {
                reserve
            };
            window.saturating_sub(reserve)
        }
        None => configured_budget,
    }
}

/// How long the trailing FlowCutter candidate may go without finding a
/// narrower decomposition before it stops, and how many restarts it may run,
/// given the window it has.
///
/// At [`FLOWCUTTER_CANDIDATE_BASE_WINDOW`] and below both are what the slot has
/// always used, which is what a window that short was tuned for.
///
/// Above it neither applies: the window ends the run. The candidate is the last
/// thing the portfolio does, so the time it does not use goes to nobody, and the
/// backend keeps the narrowest decomposition it has found, so a restart it does
/// not make can only leave width behind. What the two limits are for is a short
/// window, where a run that has stopped improving is better ended than carried
/// to the deadline; over the base window the deadline is the bound, together
/// with the restart cap a timed run carries elsewhere in the library, which is
/// high enough that the clock reaches it first.
///
/// Both read the window rather than the configured budget, since the window is
/// already the smaller of that budget and what the hard deadline has left.
pub(super) fn flowcutter_candidate_limits(
    window: Duration,
    patience: SamplingPatience,
    spent: Duration,
) -> (Option<Duration>, u32) {
    if window <= FLOWCUTTER_CANDIDATE_BASE_WINDOW {
        return (
            Some(FLOWCUTTER_CANDIDATE_PATIENCE),
            FLOWCUTTER_CANDIDATE_ITERATIONS,
        );
    }
    (
        patience.tail_patience(window, spent),
        crate::flowcutter::TIMED_ITERATIONS,
    )
}

/// What the run has spent so far, on both clocks.
#[derive(Clone, Copy)]
pub(super) struct Spent {
    pub(super) elapsed: Duration,
    pub(super) charged_units: u64,
}

impl Spent {
    /// A run that has spent nothing yet, so estimates read at the model's own
    /// rate.
    pub(super) fn unmeasured() -> Self {
        Spent {
            elapsed: Duration::ZERO,
            charged_units: 0,
        }
    }
}

/// `estimate` at the rate this run has actually been going.
///
/// The library charges graph work in the units the FlowCutter estimates are
/// written in, so the wall time a run has spent divided by the work it has
/// charged says what one modelled millisecond has cost here. On a box running
/// one solve per core it is several. The value is never scaled down: the
/// estimate at the model's own rate is the floor. Under an armed meter both
/// numbers come from the same clock and the estimate is returned unchanged.
///
/// The ratio is an upper bound on that cost rather than a measurement of it,
/// because the charge does not cover the whole run: the vendored FlowCutter
/// backend charges nothing unless the meter is armed, and preprocessing's own
/// sweeps charge nothing either way. Every millisecond they spend lands in
/// `elapsed` and nowhere in `charged_units`, so the error is one-sided and this
/// only ever comes out too large. Where that matters is [`flowcutter_window`],
/// which subtracts the reserve this sizes: too large a reserve shrinks the
/// trailing candidate's window, and near the threshold removes it.
pub(super) fn at_observed_rate(estimate: Duration, spent: Spent) -> Duration {
    let modelled = crate::meter::milliseconds_for_units(spent.charged_units);
    let elapsed = u64::try_from(spent.elapsed.as_millis()).unwrap_or(u64::MAX);
    if modelled == 0 || elapsed <= modelled {
        return estimate;
    }
    let estimate_ms = u64::try_from(estimate.as_millis()).unwrap_or(u64::MAX);
    Duration::from_millis(estimate_ms.saturating_mul(elapsed) / modelled)
}

/// What the end of a FlowCutter run costs once its window is up.
///
/// The backend tests its deadline between restarts, so it returns up to one
/// restart late, and the result is then copied out of it a bag at a time. On a
/// 1,728-vertex primal graph whose result has 114,600 bags the two came to
/// about 200 ms against a modelled restart of 172, so the reserve is two
/// restarts. Both are taken at the rate the run has been going: at the model's
/// own rate the reserve is a fraction of what a loaded machine spends here, and
/// the candidate then returns after the deadline it was sized for.
pub(super) fn flowcutter_reserve(graph: &Graph, spent: Spent) -> Duration {
    // The same work-unit model the metered path charges the backend with.
    let one_restart = Duration::from_millis(crate::meter::milliseconds_for_units(
        crate::flowcutter::iteration_work_units(
            u64::from(graph.num_vertices),
            graph.edges.len() as u64,
        ),
    ));
    at_observed_rate(RESERVE_RESTARTS * one_restart, spent)
}

/// Whether a FlowCutter candidate given `timeout` on `graph` would run at all.
///
/// Two windows are too small. Below [`MIN_FLOWCUTTER_CANDIDATE_MS`] there is no
/// room to seed useful iterations; FFI overhead alone eats tens of ms on small
/// graphs. And a graph whose setup and first restart already outlast the window
/// cannot be stopped inside it, so the run comes back long after the
/// portfolio's hard deadline with a result the caller has no time left to
/// write. Measured at a 4.75-second window: 6.8 seconds on a graph of 79,000
/// vertices and 175,000 edges, 115 seconds on one of 92,000 and 1.08 million.
pub(super) fn flowcutter_runs_in(graph: &Graph, timeout: Duration) -> bool {
    if timeout < Duration::from_millis(MIN_FLOWCUTTER_CANDIDATE_MS) {
        return false;
    }
    let first_restart = crate::flowcutter::first_restart_units(
        u64::from(graph.num_vertices),
        graph.edges.len() as u64,
    );
    Duration::from_millis(crate::meter::milliseconds_for_units(first_restart)) <= timeout
}

/// Whether the trailing FlowCutter candidate will decline the second stage of
/// the hard window, asked before the schedule is fixed.
///
/// The candidate runs after the restarts, so the widest window the schedule can
/// hand it is what the hard deadline has left when they stop at the soft one,
/// less its own reserve as [`flowcutter_window`] takes it, cap and all; the
/// reserve is smallest at the model's own rate, which is where a run that has
/// spent nothing yet reads it. A graph declined on those terms is declined on
/// any, so the second stage is free and the elimination candidates can have it.
pub(super) fn flowcutter_declines_second_stage(
    graph: &Graph,
    config: PortfolioConfig,
    soft_deadline: Option<Instant>,
    hard_deadline: Option<Instant>,
) -> bool {
    let Some(configured_budget) = config.flowcutter_budget else {
        return true;
    };
    let (Some(soft), Some(hard)) = (soft_deadline, hard_deadline) else {
        return false;
    };
    let window = flowcutter_window(
        configured_budget,
        Some(hard.saturating_duration_since(soft)),
        flowcutter_reserve(graph, Spent::unmeasured()),
    );
    !flowcutter_runs_in(graph, window)
}

pub(super) fn flowcutter_candidate(
    graph: &Graph,
    configured_budget: Duration,
    hard_deadline: Option<Instant>,
    spent: Spent,
    sampling_patience: SamplingPatience,
) -> Result<Option<(TreeDecomposition, Duration, Option<Duration>)>, Error> {
    let timeout = flowcutter_window(
        configured_budget,
        hard_deadline.map(crate::deadline::remaining),
        flowcutter_reserve(graph, spent),
    );
    if !flowcutter_runs_in(graph, timeout) {
        return Ok(None);
    }
    let (patience, iterations) =
        flowcutter_candidate_limits(timeout, sampling_patience, spent.elapsed);
    match flowcutter_decompose(graph, Budget::timed(timeout, patience, iterations)) {
        Ok(decomposition) => Ok(Some((decomposition, timeout, patience))),
        // A timed backend run may end before it has a result. The elimination
        // candidates already make the portfolio complete, so this one can be
        // absent without changing the contract.
        Err(Error::NoDecomposition | Error::TooLarge(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

/// What an admitted residual's schedule keeps at the end of the hard window for
/// the trailing FlowCutter candidate: either the fixed [`FLOWCUTTER_RESERVE`],
/// which leaves the schedule the rest of the second stage, or the whole
/// `second_stage`, which leaves the schedule nothing past the soft deadline.
///
/// `tail_budget` is what the trailing slot is configured with, and `None` where
/// there is no trailing slot. Its window is at most that budget, so this is the
/// same [`FLOWCUTTER_CANDIDATE_BASE_WINDOW`] switch [`flowcutter_window`] and
/// [`flowcutter_candidate_limits`] make on the window itself, read here from the
/// budget because the schedule is fixed before the tail is reached.
///
/// Up to the base window the tail keeps the patience and the restart cap that
/// window was tuned for, so it stops well short of the window it is given and
/// the fixed reserve is all it uses. The rest of the second stage is worth more
/// to the schedule, which on a residual this size often spends the whole soft
/// budget on its first candidate: at a ten-second budget, giving it back took a
/// 9,413-graph comparison corpus from 8,616 to 8,629 graphs at the best width
/// the field reached, and moved nothing below 10,000 residual vertices.
///
/// Above the base window the window is what ends the tail, and then the second
/// stage is worth much more to the tail than to the schedule. At a sixty-second
/// wall on 215 graphs of 10,000 to 100,000 residual vertices, against a schedule
/// and a tail that both stop at the soft deadline: the tail given the whole
/// second stage is narrower on 93 and wider on 14, the schedule given it instead
/// is narrower on 49 and wider on 65, and the two sharing it read as the
/// schedule alone does — the schedule spends the stage before the tail is
/// reached, so there is nothing left to enlarge. The same-binary repeat on those
/// graphs moves 27 one way and 32 the other.
pub(super) fn admitted_flowcutter_reserve(
    second_stage: Duration,
    tail_budget: Option<Duration>,
) -> Duration {
    match tail_budget {
        Some(budget) if budget > FLOWCUTTER_CANDIDATE_BASE_WINDOW => second_stage,
        _ => FLOWCUTTER_RESERVE,
    }
}

/// Runs vanilla FlowCutter once as a final portfolio candidate after the
/// extra-sampling loop, in whatever is left of the hard window.
pub(super) fn run_trailing_flowcutter(
    graph: &Graph,
    hard_deadline_tripped: bool,
    prepared: &mut PreparedPortfolio,
    trace: &mut TraceSink<'_>,
) -> Result<(), Error> {
    let seed = prepared.seed;
    let config = prepared.config;
    let hard_deadline = prepared.closing.hard_deadline;
    let tail_started = crate::meter::now();
    if let Some(configured_budget) = config
        .flowcutter_budget
        .filter(|_| !hard_deadline_tripped && !expired(hard_deadline))
        && let Some((decomposition, window, patience)) = flowcutter_candidate(
            graph,
            configured_budget,
            hard_deadline,
            Spent {
                elapsed: tail_started.saturating_duration_since(prepared.started),
                charged_units: crate::meter::units_spent().saturating_sub(prepared.started_units),
            },
            config.sampling_patience,
        )?
    {
        let origin = CandidateOrigin {
            stage: Stage::FlowCutter,
            seed,
            pass: Pass::Only,
        };
        let outcome = prepared.candidates.push(decomposition, origin);
        let now = crate::meter::now();
        trace.report_at(now, origin, outcome);
        // What the trailing candidate was given and what it took, where the
        // caller turned the patience rule on. The backend reports no reason for
        // stopping, so a run that ends well inside its window is where the
        // patience ended it. A run with the rule off is left alone, record
        // included: the fixed patience short windows have always had is not
        // this rule's doing.
        if let Some(patience) = patience.filter(|_| !config.sampling_patience.is_off()) {
            trace.report_at(
                now,
                origin,
                CandidateOutcome::TailBounded {
                    window,
                    patience,
                    spent: now.saturating_duration_since(tail_started),
                },
            );
        }
    }
    Ok(())
}
