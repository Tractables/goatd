use std::time::Instant;

use rustc_hash::FxHashSet;

use crate::TreeDecomposition;
use crate::decomposition::{BagPool, BagPoolLimits, SubsumedBagCompaction};
use crate::elimination::engine::OrderRun;
use crate::elimination::execution::Cutoff;

use super::trace::{CandidateOrigin, CandidateOutcome, Pass, Shape, Stage};

/// Units [`CandidateSet::push`] charges per bag vertex and per bag of the
/// decomposition it is handed: reading it into the bag pool, its quality key,
/// the compaction plan and, for a traced run, its shape, and in the end
/// freeing it. Measured at about 7 ns a bag vertex and 10 ns a bag on
/// decompositions of 187 to 6,621 vertices, where every candidate the
/// sampled restarts produce passes through here.
const PUSH_UNITS_PER_BAG_VERTEX: u64 = 6;
/// See [`PUSH_UNITS_PER_BAG_VERTEX`].
const PUSH_UNITS_PER_BAG: u64 = 8;

/// Whether the portfolio may start another candidate after this one.
///
/// A candidate that stopped at the soft cutoff has spent the construction
/// budget, not the portfolio's whole window: the schedule carries on and the
/// trailing FlowCutter slot still runs. Only the hard cutoff ends the
/// portfolio.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScheduleStop {
    Continue,
    HardDeadline,
}

/// One decomposition the portfolio produced, with the candidate that made it.
#[derive(Clone, Debug)]
pub struct Candidate {
    /// The decomposition, bags contained in an adjacent bag contracted.
    pub decomposition: TreeDecomposition,
    /// Which candidate of the schedule produced it.
    pub origin: CandidateOrigin,
}

/// A produced decomposition as the set holds it: uncompacted, with the plan
/// that compacts it and the key the compacted form sorts on.
struct Retained {
    decomposition: TreeDecomposition,
    origin: CandidateOrigin,
    compaction: SubsumedBagCompaction,
    quality_key: (u32, usize),
}

/// Produced decompositions and the incumbent width handed to later
/// elimination candidates.
pub(super) struct CandidateSet {
    retained: Vec<Retained>,
    best_quality_key: Option<(u32, usize)>,
    retain_only_best: bool,
    /// Whether a produced candidate carries its shape numbers. Only a traced
    /// run has anywhere to report them, and they cost a pass over the bags.
    report_shape: bool,
    /// The bags of every candidate, for the recombination stage. `None` where
    /// no stage is going to read them, which is the ordinary case; keeping
    /// them costs a sorted copy of each bag.
    pool: Option<BagPool>,
    deadline: Option<Instant>,
}

impl CandidateSet {
    pub(super) fn all(capacity: usize) -> Self {
        Self {
            retained: Vec::with_capacity(capacity),
            best_quality_key: None,
            retain_only_best: false,
            report_shape: false,
            pool: None,
            deadline: None,
        }
    }

    pub(super) fn best_only() -> Self {
        Self {
            retained: Vec::with_capacity(1),
            best_quality_key: None,
            retain_only_best: true,
            report_shape: false,
            pool: None,
            deadline: None,
        }
    }

    pub(super) fn with_deadline(mut self, deadline: Option<Instant>) -> Self {
        self.deadline = deadline;
        self
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.deadline
    }

    /// Report each produced candidate's shape numbers, or not. A run whose
    /// trace sink discards everything does not compute them.
    pub(super) fn reporting_shape(mut self, on: bool) -> Self {
        self.report_shape = on;
        self
    }

    /// Keep the bags of every candidate the set is given, under `limits`.
    pub(super) fn collecting_bags(mut self, limits: BagPoolLimits) -> Self {
        self.pool = Some(BagPool::new(limits));
        self
    }

    /// The collected bags, or `None` where the set was not collecting them.
    pub(super) fn bag_pool(&self) -> Option<&BagPool> {
        self.pool.as_ref()
    }

    /// The pool, to put a decomposition in that is not a candidate: one drawn
    /// only to give the recombination a differently shaped tree to read.
    pub(super) fn bag_pool_mut(&mut self) -> Option<&mut BagPool> {
        self.pool.as_mut()
    }

    /// Drop the bag pool once no remaining stage will read it, avoiding
    /// wasted `absorb` and `clone` work on later candidates.
    pub(super) fn drop_bag_pool(&mut self) {
        self.pool = None;
    }

    /// The incumbent width later elimination candidates are given as a bound.
    ///
    /// Every candidate narrower than the incumbent takes the key with it, so
    /// the key's width is the narrowest any candidate has produced.
    pub(super) fn best_width(&self) -> Option<u32> {
        self.best_quality_key.map(|key| key.0)
    }

    /// The incumbent `(width, compacted_total_bag_size)` key, if any candidate
    /// has produced a decomposition.
    pub(super) fn best_quality_key(&self) -> Option<(u32, usize)> {
        self.best_quality_key
    }

    pub(super) fn is_empty(&self) -> bool {
        self.retained.is_empty()
    }

    /// The decomposition the set would return, uncompacted, or `None` before
    /// any candidate has produced one.
    pub(super) fn best(&self) -> Option<&TreeDecomposition> {
        self.retained
            .iter()
            .min_by_key(|retained| retained.quality_key)
            .map(|retained| &retained.decomposition)
    }

    /// Record a decomposition and report what it is worth. `best` says whether
    /// the set would now return this one. Every mode compares on the key of the
    /// compacted decomposition, width first and then the total bag size once
    /// the bags contained in an adjacent bag are contracted, so the
    /// all-candidates sort and the best-only retention agree on the winner.
    pub(super) fn push(
        &mut self,
        decomposition: TreeDecomposition,
        origin: CandidateOrigin,
    ) -> CandidateOutcome {
        self.push_in_slot(decomposition, origin, origin.stage.slot())
    }

    pub(super) fn push_in_slot(
        &mut self,
        decomposition: TreeDecomposition,
        origin: CandidateOrigin,
        pool_slot: u32,
    ) -> CandidateOutcome {
        if let Some(pool) = &mut self.pool {
            pool.absorb(&decomposition, pool_slot);
        }
        let (width, total_bag_size) = decomposition.quality_key();
        crate::meter::charge(
            PUSH_UNITS_PER_BAG_VERTEX
                .saturating_mul(total_bag_size as u64)
                .saturating_add(
                    PUSH_UNITS_PER_BAG.saturating_mul(decomposition.bags().len() as u64),
                ),
        );
        let mut shape = None;
        // A candidate wider than the incumbent cannot win in either mode, and
        // a plan it will not be sorted on is not worth computing; in
        // all-candidates mode every decomposition is returned and needs one.
        let contender = self.best_quality_key.is_none_or(|best| width <= best.0);
        let mut best = false;
        if !self.retain_only_best || contender {
            // Read off the same decomposition as the width and the total bag
            // size, so the four numbers describe one set of bags. A candidate
            // the set drops is never returned, so nothing ranks it and its
            // shape is not computed.
            shape = shape_of(self.report_shape, &decomposition);
            let compaction = decomposition.subsumed_bag_compaction();
            let quality_key = (width, compaction.total_bag_size());
            best = self
                .best_quality_key
                .is_none_or(|incumbent| quality_key < incumbent);
            if best {
                self.best_quality_key = Some(quality_key);
            }
            if best || !self.retain_only_best {
                if self.retain_only_best {
                    self.retained.clear();
                }
                self.retained.push(Retained {
                    decomposition,
                    origin,
                    compaction,
                    quality_key,
                });
            }
        }
        CandidateOutcome::Produced {
            width,
            total_bag_size,
            shape,
            best,
        }
    }

    /// Record what a candidate returned, and say whether the schedule goes on.
    ///
    /// A soft-cutoff stop that completed its residual is reported as a
    /// produced decomposition, because that is what it is: the width and total
    /// bag size are the ones the portfolio now holds. Only the hard cutoff
    /// ends the schedule.
    pub(super) fn record_elimination(
        &mut self,
        run: OrderRun,
        origin: CandidateOrigin,
    ) -> (CandidateOutcome, ScheduleStop) {
        self.record_elimination_in_slot(run, origin, origin.stage.slot())
    }

    pub(super) fn record_elimination_in_slot(
        &mut self,
        run: OrderRun,
        origin: CandidateOrigin,
        pool_slot: u32,
    ) -> (CandidateOutcome, ScheduleStop) {
        match run {
            OrderRun::Completed(decomposition) => (
                self.push_in_slot(decomposition, origin, pool_slot),
                ScheduleStop::Continue,
            ),
            OrderRun::CompletedAtDeadline(Cutoff::Soft, decomposition) => (
                self.push_in_slot(decomposition, origin, pool_slot),
                ScheduleStop::Continue,
            ),
            OrderRun::CompletedAtDeadline(Cutoff::Hard, decomposition) => {
                // The candidate produced a decomposition and the hard cutoff
                // ends the schedule. The trace reports both, so a reader can
                // still see which candidate the run returns: where this is the
                // first candidate it is the winner, and no later event carries
                // `best`.
                (
                    self.push_in_slot(decomposition, origin, pool_slot),
                    ScheduleStop::HardDeadline,
                )
            }
            OrderRun::DeadlineAborted(Cutoff::Soft) => {
                (CandidateOutcome::DeadlineReached, ScheduleStop::Continue)
            }
            OrderRun::DeadlineAborted(Cutoff::Hard) => (
                CandidateOutcome::DeadlineReached,
                ScheduleStop::HardDeadline,
            ),
            OrderRun::WidthAborted => (CandidateOutcome::WidthAborted, ScheduleStop::Continue),
        }
    }

    /// Record what one of the closing stages returned, against `before`: the
    /// quality key the set held when the stage started.
    ///
    /// Those stages all read the bags of the answer the set already holds and
    /// start from it, so a result no better than `before` is the ordinary
    /// outcome rather than a failure: it is reported with its numbers and not
    /// kept, because the set holds that decomposition already. A stage that
    /// hands back nothing ran out of its share of the window, or would have
    /// held more bags than its cap allows.
    pub(super) fn record_stage(
        &mut self,
        stage: Stage,
        seed: u64,
        before: (u32, usize),
        produced: Option<TreeDecomposition>,
    ) -> CandidateOutcome {
        let Some(decomposition) = produced else {
            return CandidateOutcome::DeadlineReached;
        };
        let (width, total_bag_size) = decomposition.quality_key();
        if (width, total_bag_size) < before {
            return self.push(
                decomposition,
                CandidateOrigin {
                    stage,
                    seed,
                    pass: Pass::Only,
                },
            );
        }
        self.report_unchanged(&decomposition)
    }

    /// Report a completed refinement without retaining another candidate.
    pub(super) fn report_unchanged(&self, decomposition: &TreeDecomposition) -> CandidateOutcome {
        let (width, total_bag_size) = decomposition.quality_key();
        CandidateOutcome::Produced {
            width,
            total_bag_size,
            shape: shape_of(self.report_shape, decomposition),
            best: false,
        }
    }

    /// Every retained decomposition, compacted, with its origin, sorted
    /// ascending by width and then total bag size with ties kept in candidate
    /// order. A decomposition several candidates produced is listed once,
    /// with the origin of the first of them in that order. In best-only mode
    /// this is the winner alone.
    pub(super) fn into_candidates(self) -> Vec<Candidate> {
        let mut retained = self.retained;
        retained.sort_by_key(|retained| retained.quality_key);
        let mut out = Vec::with_capacity(retained.len());
        let mut seen = FxHashSet::default();
        let mut iter = retained.into_iter().peekable();
        while let Some(first) = iter.next() {
            let key = first.quality_key;
            let first_candidate = Candidate {
                decomposition: first.compaction.apply(first.decomposition),
                origin: first.origin,
            };
            // Decompositions with different compacted quality keys cannot share
            // a canonical bag tree, so a unique key skips `bag_tree` altogether
            // and each tied run clears its canonical copies before the next.
            if iter.peek().is_none_or(|next| next.quality_key != key) {
                out.push(first_candidate);
                continue;
            }
            seen.clear();
            seen.insert(bag_tree(&first_candidate.decomposition));
            out.push(first_candidate);
            while let Some(next) = iter.next_if(|next| next.quality_key == key) {
                let candidate = Candidate {
                    decomposition: next.compaction.apply(next.decomposition),
                    origin: next.origin,
                };
                if seen.insert(bag_tree(&candidate.decomposition)) {
                    out.push(candidate);
                }
            }
        }
        out
    }

    /// [`Self::into_candidates`] without the origins.
    pub(super) fn into_decompositions(self) -> Vec<TreeDecomposition> {
        self.into_candidates()
            .into_iter()
            .map(|candidate| candidate.decomposition)
            .collect()
    }
}

/// A decomposition's shape numbers, where `traced` says something is going to
/// read them. They cost a pass over the bags, so a run with no trace sink does
/// not compute them.
fn shape_of(traced: bool, decomposition: &TreeDecomposition) -> Option<Shape> {
    traced.then(|| Shape {
        bag_mass: decomposition.bag_mass(),
        max_separator: decomposition.max_separator(),
    })
}

/// The bags and bag tree of a decomposition in a form that does not depend on
/// the order an algorithm listed its bags or their vertices in: each bag
/// sorted, the bags sorted, and the tree's edges over the sorted positions.
/// Two orders that eliminate the same vertices in a different sequence often
/// build the same bags under the same tree, and this is what says so.
fn bag_tree(decomposition: &TreeDecomposition) -> (Vec<Vec<u32>>, Vec<(usize, usize)>) {
    let mut bags: Vec<(Vec<u32>, usize)> = decomposition
        .bags()
        .iter()
        .enumerate()
        .map(|(index, bag)| {
            let mut vertices = bag.vertices().to_vec();
            if !bag.is_sorted() {
                vertices.sort_unstable();
            }
            (vertices, index)
        })
        .collect();
    bags.sort_unstable();
    let mut position = vec![0; bags.len()];
    for (sorted, &(_, index)) in bags.iter().enumerate() {
        position[index] = sorted;
    }
    let position = &position;
    let mut edges: Vec<(usize, usize)> = decomposition
        .adjacency()
        .iter()
        .enumerate()
        .flat_map(|(left, neighbours)| {
            neighbours.iter().filter_map(move |&right| {
                (left < right).then(|| {
                    let (a, b) = (position[left], position[right]);
                    (a.min(b), a.max(b))
                })
            })
        })
        .collect();
    edges.sort_unstable();
    debug_assert!(edges.windows(2).all(|pair| pair[0] < pair[1]));
    (
        bags.into_iter().map(|(vertices, _)| vertices).collect(),
        edges,
    )
}
