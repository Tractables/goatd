//! Gain-bucket priority queues, feasible-move selection, and prefix-rollback
//! move logs shared by graph and hypergraph Fiduccia-Mattheyses passes.

use std::collections::BTreeMap;

use super::balance::FmBalance;

/// The move a localized Fiduccia-Mattheyses pass makes next: the highest-gain
/// vertex of `active` the balance window admits, as `(vertex, its gain)`.
///
/// The region is capped, so this is a linear scan of it rather than a bucket
/// queue. The comparison is strict, so a gain tie goes to whichever vertex the
/// caller listed first: the graph pass lists its region in the order the growth
/// reached it, the hypergraph pass in ascending index order.
///
/// A vertex the pass has moved is locked for the rest of the pass, so `active`
/// drops it here: the entries are compacted in place, keeping their order, and
/// a pass that makes every move it can scans half of what it would otherwise.
/// The caller keeps the full region list for its own cleanup.
pub(in crate::partition) fn select_region_move(
    active: &mut Vec<usize>,
    gain: &[i64],
    locked: &[bool],
    part: &[u8],
    vertex_weights: &[u32],
    balance: &FmBalance,
) -> Option<(usize, i64)> {
    let &FmBalance {
        weight,
        min_part_weight,
        max_part_weight,
    } = balance;
    let mut best_vertex = None;
    let mut best_gain = i64::MIN;
    // `retain` visits every entry once, in order, and keeps the order of the
    // ones it keeps, so the scan and the compaction are the same pass.
    active.retain(|&v| {
        if locked[v] {
            return false;
        }
        let from = part[v] as usize;
        let to = 1 - from;
        if weight[from] - vertex_weights[v] < min_part_weight
            || weight[to] + vertex_weights[v] > max_part_weight
        {
            return true;
        }
        if best_vertex.is_none() || gain[v] > best_gain {
            best_gain = gain[v];
            best_vertex = Some(v);
        }
        true
    });
    best_vertex.map(|vertex| (vertex, best_gain))
}

/// The move a Fiduccia-Mattheyses pass makes next: the highest-gain queued
/// vertex the balance window admits, as `(vertex, the side it leaves, its
/// gain)`.
///
/// `bq[side]` holds the queued vertices currently on `side`, and `gain`,
/// `locked` and `vertex_weights` are indexed by vertex. Side 0 is searched
/// first and the comparison is strict, so a gain tie between the sides goes to
/// side 0.
pub(in crate::partition) fn select_move(
    bq: &[GainBuckets; 2],
    gain: &[i64],
    locked: &[bool],
    vertex_weights: &[u32],
    balance: &FmBalance,
) -> Option<(usize, usize, i64)> {
    let &FmBalance {
        weight,
        min_part_weight,
        max_part_weight,
    } = balance;
    let mut best_vertex: Option<usize> = None;
    let mut best_gain = i64::MIN;
    let mut best_from: usize = 0;

    for side in 0..2 {
        let to = 1 - side;
        // Every queued vertex weighs at least one, so a side at the floor can
        // give none up and a side at the ceiling can take none. Without this the
        // search walks that side's whole queue to return nothing, once per move,
        // which is where a pass sits once it drifts to the balance boundary.
        if weight[side] <= min_part_weight || weight[to] >= max_part_weight {
            continue;
        }
        let candidate = bq[side].best_satisfying(|vertex| {
            !locked[vertex]
                && weight[side] - vertex_weights[vertex] >= min_part_weight
                && weight[to] + vertex_weights[vertex] <= max_part_weight
        });
        if let Some(vertex) = candidate {
            let g = gain[vertex];
            if g > best_gain {
                best_gain = g;
                best_vertex = Some(vertex);
                best_from = side;
            }
        }
    }

    best_vertex.map(|vertex| (vertex, best_from, best_gain))
}

/// Vertices bucketed by gain. Each bucket is a stack, so the most recently
/// inserted or updated vertex wins a gain tie.
pub(in crate::partition) struct GainBuckets {
    buckets: BTreeMap<i64, Vec<usize>>,
    /// The gain whose bucket holds `v`, or `None` when it is not queued.
    gain_of: Vec<Option<i64>>,
    /// Position of `v` within its bucket while it is queued.
    pos_in_bucket: Vec<usize>,
    /// Emptied buckets, kept for the next gain that needs one. A move
    /// re-files every neighbour of the moved vertex, so gains are occupied and
    /// vacated throughout a pass; without this each transition is a free and a
    /// malloc in the innermost loop of the bisector.
    spare: Vec<Vec<usize>>,
}

impl GainBuckets {
    /// A queue with no vertex slots, for reuse across passes.
    pub(in crate::partition) fn empty() -> Self {
        GainBuckets {
            buckets: BTreeMap::new(),
            gain_of: Vec::new(),
            pos_in_bucket: Vec::new(),
            spare: Vec::new(),
        }
    }

    /// Empty the queue and resize its per-vertex index.
    pub(in crate::partition) fn reset(&mut self, n: usize) {
        for mut bucket in std::mem::take(&mut self.buckets).into_values() {
            bucket.clear();
            self.spare.push(bucket);
        }
        self.gain_of.clear();
        self.gain_of.resize(n, None);
        self.pos_in_bucket.clear();
        self.pos_in_bucket.resize(n, usize::MAX);
    }

    /// Is `v` queued?
    pub(in crate::partition) fn contains(&self, v: usize) -> bool {
        self.gain_of[v].is_some()
    }

    /// The best-gain vertex accepted by `predicate`, left in the queue.
    /// Gain buckets and their vertices are both visited from their preferred
    /// end, preserving the queue's gain and recency ordering while allowing a
    /// temporarily balance-infeasible vertex to remain queued.
    pub(in crate::partition) fn best_satisfying(
        &self,
        mut predicate: impl FnMut(usize) -> bool,
    ) -> Option<usize> {
        self.buckets
            .iter()
            .rev()
            .flat_map(|(_, vertices)| vertices.iter().rev().copied())
            .find(|&vertex| predicate(vertex))
    }

    /// Queue `v` at `gain`. Appending is what makes the tie-break the most
    /// recent vertex rather than an arbitrary one.
    pub(in crate::partition) fn insert(&mut self, v: usize, gain: i64) {
        debug_assert!(self.gain_of[v].is_none());
        let spare = &mut self.spare;
        let bucket = self
            .buckets
            .entry(gain)
            .or_insert_with(|| spare.pop().unwrap_or_default());
        self.pos_in_bucket[v] = bucket.len();
        bucket.push(v);
        self.gain_of[v] = Some(gain);
    }

    /// Take `v` out of the queue; a no-op for a vertex that is not in it.
    pub(in crate::partition) fn remove(&mut self, v: usize) {
        let Some(gain) = self.gain_of[v].take() else {
            return;
        };
        let pos = self.pos_in_bucket[v];
        let remove_bucket = {
            let bucket = self.buckets.get_mut(&gain).expect("gain bucket missing");
            bucket.swap_remove(pos);
            if pos < bucket.len() {
                let moved = bucket[pos];
                self.pos_in_bucket[moved] = pos;
            }
            bucket.is_empty()
        };
        if remove_bucket {
            let emptied = self
                .buckets
                .remove(&gain)
                .expect("the bucket was just read");
            self.spare.push(emptied);
        }
        self.pos_in_bucket[v] = usize::MAX;
    }

    /// Re-file `v` under `new_gain`, which also puts it at the head of the
    /// tie-break among its new equals.
    pub(in crate::partition) fn update(&mut self, v: usize, new_gain: i64) {
        self.remove(v);
        self.insert(v, new_gain);
    }
}

/// The move sequence of one FM pass: the vertices it moved, the running gain
/// after each of them, and how long it has gone without bettering that gain.
///
/// Both refiners stop short of the textbook pass, which moves every vertex
/// before rolling back to the best prefix. Losing moves can escape a local
/// minimum, but a long non-improving suffix is likely to be rolled back.
pub(in crate::partition) struct MoveLog {
    moves: Vec<usize>,
    /// `cumulative_gain[i]` is the running gain after move `i`.
    cumulative_gain: Vec<i64>,
    running_gain: i64,
    limit: usize,
    best_gain: i64,
    since_improvement: usize,
}

impl MoveLog {
    pub(in crate::partition) fn empty() -> Self {
        MoveLog {
            moves: Vec::new(),
            cumulative_gain: Vec::new(),
            running_gain: 0,
            limit: 0,
            best_gain: 0,
            since_improvement: 0,
        }
    }

    /// Start a pass that ends after `limit` consecutive moves without an
    /// improvement. The sequence keeps its allocation from the pass before.
    pub(in crate::partition) fn begin(&mut self, limit: usize) {
        self.moves.clear();
        self.cumulative_gain.clear();
        self.running_gain = 0;
        self.limit = limit;
        self.best_gain = 0;
        self.since_improvement = 0;
    }

    /// Record a move of `v` worth `gain`, reporting whether the pass has
    /// stalled.
    pub(in crate::partition) fn record(&mut self, v: usize, gain: i64) -> bool {
        self.running_gain += gain;
        self.moves.push(v);
        self.cumulative_gain.push(self.running_gain);

        if self.running_gain > self.best_gain {
            self.best_gain = self.running_gain;
            self.since_improvement = 0;
            false
        } else {
            self.since_improvement += 1;
            self.since_improvement >= self.limit
        }
    }

    /// Keep the best prefix of the recorded sequence and undo everything after
    /// it, reporting whether anything survived.
    ///
    /// `part` holds the moves in the order they were recorded. A strictly
    /// positive best prefix gain is required, so a pass that only matched the
    /// starting cut reports no improvement and unwinds completely rather than
    /// handing back an equal-cut partition the caller would loop on. On
    /// `false` — an empty sequence included — `part` comes back exactly as the
    /// pass found it.
    pub(in crate::partition) fn commit(&mut self, part: &mut [u8]) -> bool {
        if self.moves.is_empty() {
            return false;
        }

        let mut best_index = None;
        let mut best_prefix_gain = 0i64;
        for (index, &gain) in self.cumulative_gain.iter().enumerate() {
            if gain > best_prefix_gain {
                best_prefix_gain = gain;
                best_index = Some(index);
            }
        }

        let Some(best_index) = best_index else {
            for &v in self.moves.iter().rev() {
                part[v] = 1 - part[v];
            }
            return false;
        };

        for &v in self.moves[(best_index + 1)..].iter().rev() {
            part[v] = 1 - part[v];
        }

        true
    }
}
