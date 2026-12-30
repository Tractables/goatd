//! Shared bookkeeping for graph and hypergraph bisection.
//!
//! Their cut objectives and gain formulas differ. Balance bounds, projection
//! between levels, move rollback, gain queues, and stall detection do not, so
//! those operations live here without depending on either representation.
//!
//! # Where the two bisectors differ, and why
//!
//! - **What the caller asked for.** The graph bisector's consumers want a
//!   small separator; the hypergraph bisector's want a small hyperedge cut.
//! - **One sweep against best-of-N.** The graph side takes a single
//!   well-refined pass. Minimum edge cut does not correlate with minimum
//!   separator width, so it does not rank whole restarts by edge cut. The
//!   hypergraph side does rank restarts by its stated cut objective. Its
//!   restart and V-cycle counts both scale with the square root of effort.
//! - **Restarts of the initial partition.** Fixed at 4 on the graph side; 6
//!   above 30 vertices and 4 below on the hypergraph side.
//! - **The greedy-growing gain.** The graph side updates a score incrementally
//!   that ranks candidates but is not the cut reduction; the hypergraph side
//!   recomputes the exact gain each step, paying a scan of every unplaced
//!   vertex's incidences for it.
//! - **What a stopped sweep hands back.** Both read the cutoff in the loops
//!   they spend their time in, so both answer a caller's stop flag. The graph
//!   side has one sweep to lose and gives the index split. The hypergraph side
//!   ranks restarts, so it keeps the best restart that finished and falls back
//!   to the index split only when none did.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::time::Instant;

use crate::Error;
use crate::deadline::expired;
use crate::elimination::execution::DeadlinePacer;
use crate::rng::Xorshift64;

/// The vertex count at or below which coarsening stops and the coarsest level
/// is partitioned.
pub(super) const MIN_COARSEN_SIZE: usize = 20;

/// Whether a level that contracted `num_fine` vertices into `num_coarse` shrank
/// enough to be worth keeping.
///
/// Tuned floor of 10%: matching can leave most vertices unmatched, and a level
/// that barely shrinks costs a pass over the structure and a rebuild while
/// buying almost nothing above it.
pub(super) fn shrank_enough(num_fine: usize, num_coarse: usize) -> bool {
    num_coarse < num_fine * 9 / 10
}

/// How many V-cycles at most follow the first sweep, by vertex count.
///
/// Arbitrary tuned thresholds: more cycles for larger inputs, where quality
/// matters more. The hypergraph side scales this by its effort budget.
pub(super) fn max_vcycles(num_vertices: usize) -> usize {
    if num_vertices >= 400 {
        4
    } else if num_vertices >= 100 {
        2
    } else {
        1
    }
}

/// The cutoff a bisection runs under, and the pacing of its clock reads.
///
/// A bisection is a tree of loops — coarsening levels, refinement passes, the
/// moves inside a pass, the growth of an initial partition — and any of them
/// can be the one running when the cutoff passes, so all of them ask here. The
/// answer is sticky: the first loop to see the cutoff reached sets it, and
/// every enclosing loop reads it and stops too, without another clock read.
///
/// With no cutoff nothing here reads a clock — a caller's stop flag and an
/// enclosing wall cutoff are still read, and neither of those is a clock read
/// until one is set — which is what lets
/// [`multilevel_graph_bisect`](crate::partition::multilevel_graph_bisect) say
/// that one seed gives one bisection.
pub(super) struct BisectionStop {
    deadline: Option<Instant>,
    pacer: DeadlinePacer,
    stopped: bool,
}

impl BisectionStop {
    pub(super) fn new(deadline: Option<Instant>) -> Self {
        Self {
            deadline,
            pacer: DeadlinePacer::new(),
            stopped: false,
        }
    }

    /// Count one iteration and report whether the bisection should stop,
    /// reading the clock as often as the rest of the library does.
    pub(super) fn reached(&mut self) -> bool {
        if !self.stopped && self.pacer.due() && expired(self.deadline) {
            self.stopped = true;
        }
        self.stopped
    }

    /// Whether the cutoff has already stopped this bisection, without counting
    /// an iteration or reading the clock. For the loops that only need to know
    /// whether an inner one gave up.
    pub(super) fn stopped(&self) -> bool {
        self.stopped
    }
}

/// Check the balance tolerance shared by both public bisectors.
pub(super) fn validate_max_imbalance(value: f64, kind: &str) -> Result<(), Error> {
    if !value.is_finite() || !(0.0..=0.5).contains(&value) {
        return Err(Error::InvalidInput(format!(
            "{kind} imbalance must be in 0.0..=0.5, got {value}"
        )));
    }
    Ok(())
}

/// The bisection of `n` vertices by index: the first half to side 0, the rest
/// to side 1.
///
/// The answer both bisectors fall back on when the partitioner has nothing to
/// work with — no edges at all, or a pass that put every vertex on one side.
/// Neither is a partition a caller can recurse into, and a caller that asked
/// for a bisection has to get two non-empty sides for any `n >= 2`.
pub(super) fn index_split(n: usize) -> Vec<u8> {
    let mut part = vec![0u8; n];
    part[n / 2..].fill(1);
    part
}

/// The bisection of `n` vertices that needs no partitioner at all, for the
/// three sizes where there is only one answer; `None` once there is a choice
/// to make.
pub(super) fn tiny_bisection(n: usize) -> Option<Vec<u8>> {
    match n {
        0 => Some(Vec::new()),
        1 => Some(vec![0]),
        2 => Some(vec![0, 1]),
        _ => None,
    }
}

/// Project a fine bisection onto coarse vertices by majority vote, with ties
/// assigned to side 0.
pub(super) fn project_to_coarse(
    fine: &[u8],
    mapping: &[u32],
    num_coarse_vertices: usize,
    counts: &mut Vec<[u32; 2]>,
    coarse: &mut Vec<u8>,
) {
    counts.clear();
    counts.resize(num_coarse_vertices, [0, 0]);
    for (vertex, &coarse_vertex) in mapping.iter().enumerate() {
        counts[coarse_vertex as usize][fine[vertex] as usize] += 1;
    }

    coarse.clear();
    coarse.resize(num_coarse_vertices, 0);
    for vertex in 0..num_coarse_vertices {
        coarse[vertex] = u8::from(counts[vertex][1] > counts[vertex][0]);
    }
}

/// Lift a coarse bisection to the fine vertices represented by `mapping`.
pub(super) fn lift_to_fine(coarse: &[u8], mapping: &[u32], fine: &mut Vec<u8>) {
    fine.clear();
    fine.extend(mapping.iter().map(|&vertex| coarse[vertex as usize]));
}

/// `ceil((0.5 + max_imbalance) * total)`, the most either side of a bisection
/// may hold, for `max_imbalance` in `0.0..=0.5`.
///
/// Evaluated in exact integer arithmetic at the lower boundary of
/// `max_imbalance`'s IEEE-754 round-to-nearest-even interval, so any real
/// imbalance `r` (decimal such as `0.05` or rational such as `1/6`, `2/7`,
/// `1/15`, `1/11`) that rounds to `max_imbalance` never produces a bound above
/// `ceil((0.5 + r) * total)`.
pub(super) fn max_side_weight(total: u64, max_imbalance: f64) -> u64 {
    if total == 0 {
        return 0;
    }
    if max_imbalance <= 0.0 {
        return total.div_ceil(2);
    }
    if max_imbalance >= 0.5 {
        return total;
    }

    // Lower midpoint `p / 2^k` of `max_imbalance`'s IEEE-754 rounding interval
    // (`1 <= p < 2^55`, `55 <= k <= 1075`). Under round-to-nearest-even, an odd
    // trailing bit excludes the midpoint (`r > p / 2^k`); an even bit includes
    // it (`r >= p / 2^k`).
    let bits = max_imbalance.to_bits();
    let exp_bits = ((bits >> 52) & 0x7ff) as u32;
    let frac = bits & ((1u64 << 52) - 1);
    let (p, k) = if exp_bits == 0 {
        (2 * frac - 1, 1075)
    } else if frac == 0 && exp_bits > 1 {
        ((1u64 << 54) - 1, 1077 - exp_bits)
    } else {
        let mantissa = (1u64 << 52) | frac;
        (2 * mantissa - 1, 1076 - exp_bits)
    };

    let half = total / 2;
    // For `k >= 120`, `total * p < 2^64 * 2^55 = 2^119 < 2^(k - 1)`, so
    // `0 < total * (p / 2^k) < 0.5` and `total * (0.5 + p / 2^k)` lies
    // strictly inside `(half, half + 1)` whether `total` is even or odd.
    if k >= 120 {
        return half + 1;
    }

    let prod = u128::from(total) * u128::from(p);
    let num = prod + (u128::from(total & 1) << (k - 1));
    let extra = if bits & 1 == 1 {
        (num >> k) + 1
    } else {
        let denom = 1u128 << k;
        (num + denom - 1) >> k
    };
    half + extra as u64
}

/// Enforce the public bisection contract after uncoarsening. At the finest
/// level every vertex has unit weight, so moving the last assignments from an
/// oversized side repairs the count while changing as few vertices as
/// possible. For two or more vertices, each side retains at least one.
pub(super) fn repair_bisection(mut part: Vec<u8>, max_imbalance: f64) -> Vec<u8> {
    let num_vertices = part.len();
    if num_vertices < 2 {
        return part;
    }

    let max_side_size =
        (max_side_weight(num_vertices as u64, max_imbalance) as usize).min(num_vertices - 1);
    let side_zero_size = part.iter().filter(|&&side| side == 0).count();
    if side_zero_size > max_side_size {
        let mut to_move = side_zero_size - max_side_size;
        for side in part.iter_mut().rev() {
            if *side == 0 && to_move > 0 {
                *side = 1;
                to_move -= 1;
            }
        }
    } else if num_vertices - side_zero_size > max_side_size {
        let mut to_move = num_vertices - side_zero_size - max_side_size;
        for side in part.iter_mut().rev() {
            if *side == 1 && to_move > 0 {
                *side = 0;
                to_move -= 1;
            }
        }
    }
    part
}

/// The weight window either side of a bisection has to stay in under
/// `max_imbalance`, as `(min, max)`.
///
/// One bound, applied to both sides: whatever `max_imbalance` allows the heavy
/// side is denied to the light one. Weights are in fine-vertex units, so at coarse
/// levels a single vertex can be too heavy to move anywhere.
pub(super) fn balance_bounds(vertex_weights: &[u32], max_imbalance: f64) -> (u32, u32) {
    let total_weight: u32 = vertex_weights.iter().sum();
    let max_part_weight = max_side_weight(u64::from(total_weight), max_imbalance) as u32;
    let min_part_weight = total_weight.saturating_sub(max_part_weight);
    (min_part_weight, max_part_weight)
}

/// The balance a Fiduccia-Mattheyses pass starts from: the weight already on
/// each side of the partition, and the window a move has to leave both sides
/// inside.
pub(super) struct FmBalance {
    /// Total vertex weight on each side.
    pub(super) weight: [u32; 2],
    /// The lightest a side may become.
    pub(super) min_part_weight: u32,
    /// The heaviest a side may become.
    pub(super) max_part_weight: u32,
}

/// Weigh `part` and read off the balance window, or `None` when there is
/// nothing for a pass to do — with two vertices or fewer, moving one cannot
/// improve a cut without emptying a side.
///
/// `n` is the vertex count of the graph `part` partitions; `vertex_weights` is that
/// graph's vertex weights.
pub(super) fn fm_balance(
    n: usize,
    vertex_weights: &[u32],
    part: &[u8],
    max_imbalance: f64,
) -> Option<FmBalance> {
    if n <= 2 {
        return None;
    }
    let (min_part_weight, max_part_weight) = balance_bounds(vertex_weights, max_imbalance);
    let mut weight = [0u32; 2];
    for v in 0..n {
        weight[part[v] as usize] += vertex_weights[v];
    }
    Some(FmBalance {
        weight,
        min_part_weight,
        max_part_weight,
    })
}

/// The order a coarsening level's matching sweep visits vertices in: degree
/// ascending, with each run of equal degree shuffled.
///
/// Sorted Heavy-Edge Matching (Karypis & Kumar 1998): the ascending degree
/// leaves high-degree hubs to match last, with connected partners. Leaving ties
/// in vertex-index order would make every level of every restart match the same
/// pairs first, which is what the shuffle is for.
///
/// `degree` answers for a vertex of the graph or hypergraph being coarsened —
/// its edge count or its incident-hyperedge count — and `vertex_weights` is that
/// structure's.
pub(super) fn matching_order(
    n: usize,
    degree: impl Fn(usize) -> u32,
    vertex_weights: &[u32],
    rng: &mut Xorshift64,
) -> Vec<usize> {
    let mut perm: Vec<usize> = (0..n).collect();
    perm.sort_by_key(|&v| (degree(v), vertex_weights[v]));
    let mut i = 0;
    while i < n {
        let mut j = i + 1;
        let run_degree = degree(perm[i]);
        while j < n && degree(perm[j]) == run_degree {
            j += 1;
        }
        for k in (i + 1..j).rev() {
            let l = i + rng.below(k - i + 1);
            perm.swap(k, l);
        }
        i = j;
    }
    perm
}

/// The best partner among `candidates` for vertex `v`, preferring same-side
/// partners under `part`, then highest connection weight, then lowest vertex
/// index on ties.
pub(super) fn select_best_neighbor(
    v: usize,
    part: Option<&[u8]>,
    candidates: impl IntoIterator<Item = (u32, u32)>,
) -> Option<u32> {
    let mut best_neighbor = None;
    let mut best_weight: u32 = 0;
    let mut best_same_part = false;
    for (nb, w) in candidates {
        let same_part = part.is_some_and(|p| p[nb as usize] == p[v]);
        if same_part && !best_same_part {
            best_weight = w;
            best_neighbor = Some(nb);
            best_same_part = true;
        } else if same_part == best_same_part
            && (w > best_weight || (w == best_weight && best_neighbor.is_none_or(|best| nb < best)))
        {
            best_weight = w;
            best_neighbor = Some(nb);
        }
    }
    best_neighbor
}

/// Record the coarsening choice for vertex `v` in `match_of` and `coarse_id`,
/// advancing `num_coarse` by one coarse vertex.
///
/// When `best_neighbor` is `None` (every neighbor is already matched), `v`
/// crosses the level alone, which is why a level can shrink by less than half
/// and why [`shrank_enough`] is checked afterwards.
pub(super) fn record_match(
    v: usize,
    best_neighbor: Option<u32>,
    match_of: &mut [Option<u32>],
    coarse_id: &mut [u32],
    num_coarse: &mut u32,
) {
    if let Some(neighbor) = best_neighbor {
        match_of[v] = Some(neighbor);
        match_of[neighbor as usize] = Some(v as u32);
        coarse_id[v] = *num_coarse;
        coarse_id[neighbor as usize] = *num_coarse;
    } else {
        match_of[v] = Some(v as u32);
        coarse_id[v] = *num_coarse;
    }
    *num_coarse += 1;
}

/// Sum fine vertex weights into coarse vertex weights according to `coarse_id`.
pub(super) fn coarse_vertex_weights(
    num_coarse: usize,
    coarse_id: &[u32],
    fine_weights: &[u32],
) -> Vec<u32> {
    let mut coarse = vec![0u32; num_coarse];
    for (v, &cv) in coarse_id.iter().enumerate() {
        coarse[cv as usize] += fine_weights[v];
    }
    coarse
}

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
pub(super) fn select_region_move(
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
pub(super) fn select_move(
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

/// Fills side 0 in random order while the next vertex still fits under half the
/// total weight.
///
/// A vertex that does not fit is skipped and never reconsidered, so at coarse
/// levels — where vertex weights are large and uneven — side 0 can finish well
/// short of half. FM is what pulls the result back toward balance.
pub(super) fn random_bisection(vertex_weights: &[u32], rng: &mut Xorshift64) -> Vec<u8> {
    let n = vertex_weights.len();
    let total_weight: u32 = vertex_weights.iter().sum();
    let target = total_weight / 2;

    let mut perm: Vec<usize> = (0..n).collect();
    for i in (1..n).rev() {
        let j = rng.below(i + 1);
        perm.swap(i, j);
    }

    let mut part = vec![1u8; n];
    let mut weight0: u32 = 0;
    for &v in &perm {
        if weight0 + vertex_weights[v] <= target {
            part[v] = 0;
            weight0 += vertex_weights[v];
        }
    }
    part
}

/// Run `restarts` greedy-growing starts and `restarts` random-bisection + FM
/// starts on the coarsest level and return the partition with the smallest cut.
pub(super) fn select_initial_partition(
    vertex_weights: &[u32],
    restarts: usize,
    rng: &mut Xorshift64,
    stop: &mut BisectionStop,
    mut grow: impl FnMut(usize, &mut BisectionStop) -> Vec<u8>,
    mut refine: impl FnMut(&mut [u8], &mut BisectionStop),
    mut cut: impl FnMut(&[u8]) -> u64,
) -> Vec<u8> {
    let n = vertex_weights.len();
    if n == 0 {
        return Vec::new();
    }
    if n == 1 {
        return vec![0];
    }

    let mut best_part = Vec::new();
    // Wider than a `u32` cut so a candidate whose total hyperedge weight is
    // `u32::MAX` still beats the initial sentinel.
    let mut best_cut = u64::MAX;
    let count = restarts.min(n);

    for _ in 0..count {
        let seed = rng.below(n);
        let part = grow(seed, stop);
        if stop.stopped() {
            return part;
        }
        let candidate_cut = cut(&part);
        if candidate_cut < best_cut {
            best_cut = candidate_cut;
            best_part = part;
        }
    }

    // Random starts get an FM pass before being scored; grown ones are scored
    // as produced.
    for _ in 0..count {
        let mut part = random_bisection(vertex_weights, rng);
        refine(&mut part, stop);
        if stop.stopped() {
            return part;
        }
        let candidate_cut = cut(&part);
        if candidate_cut < best_cut {
            best_cut = candidate_cut;
            best_part = part;
        }
    }

    best_part
}

/// Vertices bucketed by gain. Each bucket is a stack, so the most recently
/// inserted or updated vertex wins a gain tie.
pub(super) struct GainBuckets {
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
    /// An empty queue over `n` vertices, for tests. Both refiners keep their
    /// queues in scratch and reset them per pass instead.
    #[cfg(test)]
    pub(super) fn new(n: usize) -> Self {
        let mut queue = GainBuckets::empty();
        queue.reset(n);
        queue
    }

    /// A queue with no vertex slots, for reuse across passes.
    pub(super) fn empty() -> Self {
        GainBuckets {
            buckets: BTreeMap::new(),
            gain_of: Vec::new(),
            pos_in_bucket: Vec::new(),
            spare: Vec::new(),
        }
    }

    /// Empty the queue and resize its per-vertex index.
    pub(super) fn reset(&mut self, n: usize) {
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
    pub(super) fn contains(&self, v: usize) -> bool {
        self.gain_of[v].is_some()
    }

    /// The best-gain vertex accepted by `predicate`, left in the queue.
    /// Gain buckets and their vertices are both visited from their preferred
    /// end, preserving the queue's gain and recency ordering while allowing a
    /// temporarily balance-infeasible vertex to remain queued.
    pub(super) fn best_satisfying(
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
    pub(super) fn insert(&mut self, v: usize, gain: i64) {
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
    pub(super) fn remove(&mut self, v: usize) {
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
    pub(super) fn update(&mut self, v: usize, new_gain: i64) {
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
pub(super) struct MoveLog {
    moves: Vec<usize>,
    /// `cumulative_gain[i]` is the running gain after move `i`.
    cumulative_gain: Vec<i64>,
    running_gain: i64,
    limit: usize,
    best_gain: i64,
    since_improvement: usize,
}

impl MoveLog {
    pub(super) fn empty() -> Self {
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
    pub(super) fn begin(&mut self, limit: usize) {
        self.moves.clear();
        self.cumulative_gain.clear();
        self.running_gain = 0;
        self.limit = limit;
        self.best_gain = 0;
        self.since_improvement = 0;
    }

    /// Record a move of `v` worth `gain`, reporting whether the pass has
    /// stalled.
    pub(super) fn record(&mut self, v: usize, gain: i64) -> bool {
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
    pub(super) fn commit(&mut self, part: &mut [u8]) -> bool {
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
