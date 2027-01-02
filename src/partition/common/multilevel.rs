//! Coarsening thresholds, matching helpers, initial-partition selection, level
//! projection/lifting, and the shared multilevel V-cycle driver.

use super::BisectionStop;
use super::balance::{index_split, repair_bisection};
use crate::rng::Xorshift64;

/// The vertex count at or below which coarsening stops and the coarsest level
/// is partitioned.
pub(in crate::partition) const MIN_COARSEN_SIZE: usize = 20;

/// Whether a level that contracted `num_fine` vertices into `num_coarse` shrank
/// enough to be worth keeping.
///
/// Tuned floor of 10%: matching can leave most vertices unmatched, and a level
/// that barely shrinks costs a pass over the structure and a rebuild while
/// buying almost nothing above it.
pub(in crate::partition) fn shrank_enough(num_fine: usize, num_coarse: usize) -> bool {
    num_coarse < num_fine * 9 / 10
}

/// How many V-cycles at most follow the first sweep, by vertex count.
///
/// Arbitrary tuned thresholds: more cycles for larger inputs, where quality
/// matters more. The hypergraph side scales this by its effort budget.
pub(in crate::partition) fn max_vcycles(num_vertices: usize) -> usize {
    if num_vertices >= 400 {
        4
    } else if num_vertices >= 100 {
        2
    } else {
        1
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
pub(in crate::partition) fn matching_order(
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
pub(in crate::partition) fn select_best_neighbor(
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
pub(in crate::partition) fn record_match(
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
pub(in crate::partition) fn coarse_vertex_weights(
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
pub(in crate::partition) fn select_initial_partition(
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

/// Representation-specific hooks for [`multilevel_pass`] and
/// [`multilevel_bisect_once`].
pub(in crate::partition) trait MultilevelTarget: Sized {
    type Scratch;

    fn num_vertices(&self) -> usize;

    fn coarsen_one(&self, rng: &mut Xorshift64, part: Option<&[u8]>) -> Option<(Self, Vec<u32>)>;

    fn initial_partition(
        &self,
        rng: &mut Xorshift64,
        max_imbalance: f64,
        scratch: &mut Self::Scratch,
        stop: &mut BisectionStop,
    ) -> Vec<u8>;

    fn refine_level(
        &self,
        part: &mut [u8],
        max_imbalance: f64,
        scratch: &mut Self::Scratch,
        stop: &mut BisectionStop,
    );

    fn refine_finest_level(
        &self,
        part: &mut [u8],
        max_imbalance: f64,
        scratch: &mut Self::Scratch,
        stop: &mut BisectionStop,
    );

    fn cut(&self, part: &[u8]) -> u64;
}

/// One coarsen -> partition -> uncoarsen sweep; returns 0/1 per vertex of
/// `target`.
///
/// `part` is an existing partition of `target` to improve rather than replace:
/// it is projected down as the levels are built, coarsening is told to keep its
/// two sides apart, and no initial partition is taken. That is the V-cycle
/// (Karypis & Kumar 1998, Section 5.4).
///
/// A sweep `stop` cut short returns whatever the phase it was in had reached,
/// which the caller discards.
pub(in crate::partition) fn multilevel_pass<T: MultilevelTarget>(
    target: &T,
    part: Option<&[u8]>,
    rng: &mut Xorshift64,
    max_imbalance: f64,
    scratch: &mut T::Scratch,
    stop: &mut BisectionStop,
) -> Vec<u8> {
    let n = target.num_vertices();
    // Pre-allocated once, reused across all levels: avoids O(L²) reallocation.
    let mut count_scratch: Vec<[u32; 2]> = Vec::with_capacity(n);
    let mut proj_scratch: Vec<u8> = Vec::with_capacity(n);
    // Coarsening. Each level contracts matched pairs, so `levels` ends up
    // ordered finest-first and `current` walks down to the coarsest target.
    let mut levels: Vec<(T, Vec<u32>)> = Vec::new();
    let mut current = target;
    // The caller's partition carried down the levels built so far. It is still
    // the caller's fine partition that is projected, one level at a time, and
    // not a partition the refinement produced — projecting a refined coarse
    // partition instead degrades quality here. `project_to_coarse` clears its
    // scratch and reads only the partition and the mapping, so extending this
    // by a level gives what replaying every level from the fine partition gave.
    let mut carried: Option<Vec<u8>> = part.map(<[u8]>::to_vec);
    loop {
        if stop.reached() {
            return index_split(n);
        }
        if let Some((coarse, mapping)) = current.coarsen_one(rng, carried.as_deref()) {
            if let Some(carried) = carried.as_mut() {
                let nc = coarse.num_vertices();
                project_to_coarse(carried, &mapping, nc, &mut count_scratch, &mut proj_scratch);
                std::mem::swap(carried, &mut proj_scratch);
            }
            levels.push((coarse, mapping));
            current = &levels.last().expect("a level was just pushed").0;
        } else {
            break;
        }
    }

    // Coarsest level: either the caller's partition projected the whole way
    // down, or a fresh one grown here. This is the only point in the sweep
    // where a partition is created rather than improved.
    let mut result_part =
        carried.unwrap_or_else(|| current.initial_partition(rng, max_imbalance, scratch, stop));

    // Coarse weights carry the summed weight of everything contracted into
    // them, so a move here is worth many fine edges/hyperedges.
    current.refine_level(&mut result_part, max_imbalance, scratch, stop);

    // Uncoarsening. Each step hands every fine vertex its coarse vertex's side,
    // then refines with the freedom the finer level exposes; only the finest
    // level pays for the extra finest-level passes on top.
    for (li, (_, mapping)) in levels.iter().enumerate().rev() {
        if stop.reached() {
            break;
        }
        lift_to_fine(&result_part, mapping, &mut proj_scratch);
        std::mem::swap(&mut result_part, &mut proj_scratch);

        let fine = if li > 0 { &levels[li - 1].0 } else { target };

        if li == 0 {
            fine.refine_finest_level(&mut result_part, max_imbalance, scratch, stop);
        } else {
            fine.refine_level(&mut result_part, max_imbalance, scratch, stop);
        }
    }

    repair_bisection(result_part, max_imbalance)
}

/// One full multilevel bisection: an initial pass followed by up to
/// `num_vcycles` improving V-cycles. Returns `None` if `stop` fires during the
/// initial pass; if `stop` fires during a V-cycle, retains the last completed
/// pass.
pub(in crate::partition) fn multilevel_bisect_once<T: MultilevelTarget>(
    target: &T,
    num_vcycles: usize,
    rng: &mut Xorshift64,
    max_imbalance: f64,
    scratch: &mut T::Scratch,
    stop: &mut BisectionStop,
) -> Option<Vec<u8>> {
    let mut part = multilevel_pass(target, None, rng, max_imbalance, scratch, stop);
    if stop.stopped() {
        return None;
    }

    // The first cycle that fails to improve ends the loop, so `num_vcycles` is
    // a ceiling rather than a count.
    for _ in 0..num_vcycles {
        let old_cut = target.cut(&part);
        let new_part = multilevel_pass(target, Some(&part), rng, max_imbalance, scratch, stop);
        if stop.stopped() {
            break;
        }
        let new_cut = target.cut(&new_part);
        if new_cut < old_cut {
            part = new_part;
        } else {
            break;
        }
    }

    Some(part)
}
