//! The tie-set-sampling cores.
//!
//! These stay outside the deterministic greedy skeleton on purpose. They do not pop from
//! a heap: they draw a vertex at random from the minimum-priority bucket of a
//! [`BucketMap`] — or, with a `band`, from every bucket within `band` of the
//! minimum — so there is no lazy deletion and nothing to discard on a pop.
//! `eliminate_sampled_min_fill` also has no clique-residual fast drain — at
//! fill 0 every remaining vertex ties, and draining them in index order would
//! change the sampled order. Folding them into the skeleton would mean more
//! hooks that only they use, and the sampling loop would be harder to read
//! for it, not easier.
//!
//! The fill-based sampling cores keep their buckets exact.
//! `eliminate_sampled_min_degree` does not: it marks a neighbour of the
//! eliminated vertex and refiles its degree at the draw that lands on it.
//! Eliminating `v` leaves `u` at `deg(u) - 1 + fill(u)`, which can be below the
//! key `u` is filed under, and while it sits one bucket too high it is outside
//! the minimum band, so the draw is over the tie set the buckets hold rather
//! than the one the live degrees define.

use std::time::Instant;

use super::bucket_map::{BucketMap, BucketStorage, uniform_sampling_mass};
use super::fill_affected::FillAffected;
use super::fill_count::FillScratch;
use crate::deadline::{DeadlinePacer, expired};
use crate::elimination::execution::{
    Cutoff, ElimExit, ElimSink, ElimStop, exceeds_width_bound, take_bag,
};
use crate::elimination::graph::EliminationGraph;
use crate::rng::search_stream;

/// The graph-sized buffers one sampled elimination works in.
///
/// A portfolio runs a sampled core thousands of times over the same residual,
/// and a fresh set of these is a few hundred kilobytes of zeroed pages per
/// run — enough to be mapped and unmapped each time. The caller keeps one set
/// and hands it to every run instead. A run resets what it takes rather than
/// what it leaves, since a run that stops at its deadline stops in the middle
/// of its own state.
pub(in crate::elimination) struct SampleScratch {
    /// The marker the seeding scan counts fill from.
    fill: FillScratch,
    /// What each elimination reads for the scores it disturbs.
    affected: FillAffected,
    /// The priority buckets the draw picks from.
    buckets: BucketStorage,
    /// The live neighbours of the vertex being eliminated.
    live_nbrs: Vec<u32>,
    /// Each vertex's fill, for the scores that do not file it as the key.
    fills: Vec<u64>,
    /// Which degrees the min-degree sampler has still to re-file.
    degree_stale: Vec<bool>,
}

impl SampleScratch {
    /// Buffers for no graph at all: every run sizes them to its own.
    pub(in crate::elimination) fn new() -> Self {
        Self {
            fill: FillScratch::new(0),
            affected: FillAffected::new(0),
            buckets: BucketStorage::new(),
            live_nbrs: Vec::new(),
            fills: Vec::new(),
            degree_stale: Vec::new(),
        }
    }
}

/// Units the sampled fill cores charge for each vertex they eliminate, beyond
/// the graph work and the bucket moves they charge as they go: filing the
/// vertex at the start, the draw, taking its bag and recording it, and the
/// queue the fill repair drains.
const SAMPLED_FILL_STEP_UNITS: u64 = 300;

/// Per-elimination overhead for sampled min-degree, which has no fill repair.
const SAMPLED_DEGREE_STEP_UNITS: u64 = 90;

/// How a sampled core draws: the weights that bias the tie set, how far above
/// the minimum score the tie set reaches, and which stream the draws come
/// from.
#[derive(Clone, Copy)]
pub(in crate::elimination) struct SampleDraw<'a> {
    /// One weight per graph vertex; a smaller weight is drawn more often.
    pub(in crate::elimination) weights: &'a [u32],
    /// The band above the minimum score, in the score's own units. 0 draws
    /// from the vertices tied at the minimum, as the samplers always have.
    pub(in crate::elimination) band: u64,
    /// Selects the RNG stream the tie-set draws come from.
    pub(in crate::elimination) seed: u64,
}

/// Cached inputs a sampled core can seed its initial buckets from instead of
/// scanning and recounting the whole graph.
#[derive(Clone, Copy, Default)]
pub(in crate::elimination) struct SampleSeed<'a> {
    pub(in crate::elimination) initial_fill: Option<&'a [u64]>,
    pub(in crate::elimination) active: Option<&'a [u32]>,
    /// When true and `initial_fill` is absent, stop the initial fill scan once
    /// `setup_deadline` (or a stop flag / wall cutoff) expires.
    pub(in crate::elimination) abortable_setup: bool,
    pub(in crate::elimination) setup_deadline: Option<Instant>,
}

/// Quantization factor for [`FillPriority::Relative`]: bucket keys are
/// `ceil(fill * RELATIVE_FILL_SCALE / degree.max(1))`, so key 0 holds
/// simplicial vertices alone and every vertex with degree `d` has key at most
/// `8 * (d - 1)`, well inside [`super::bucket_map::PriorityBuckets`]'s dense slots.
pub(super) const RELATIVE_FILL_SCALE: u64 = 16;

/// A vertex's bucket key, and the live vertex count a negative coefficient
/// counts down from.
///
/// That count is the graph's active vertices when the run began, not its
/// vertex range and not the count as it shrinks: every key in one run has to
/// measure from the same point, or two vertices scored at different moments
/// land in the wrong order. Reading it from the range instead would add the
/// vertices preprocessing already removed to every key, which on a large input
/// with a small residual is most of the key and pushes the whole run out of
/// [`BucketMap`]'s dense keys into its overflow map.
#[derive(Clone, Copy)]
pub(super) enum FillPriority {
    Fill,
    FillDegree { coefficient: i8, live: u64 },
    Relative { scale: u64 },
}

impl FillPriority {
    pub(super) fn key(self, fill: u64, degree: u64) -> u64 {
        match self {
            Self::Fill => fill,
            Self::FillDegree { coefficient, .. } if coefficient >= 0 => {
                fill.saturating_add(degree.saturating_mul(coefficient as u64))
            }
            Self::FillDegree { coefficient, live } => {
                debug_assert!(degree <= live);
                fill.saturating_add(
                    live.saturating_sub(degree)
                        .saturating_mul(u64::from(coefficient.unsigned_abs())),
                )
            }
            Self::Relative { scale } => {
                debug_assert!(scale > 0);
                fill.saturating_mul(scale).div_ceil(degree.max(1))
            }
        }
    }

    pub(super) fn tracks_fill_separately(self) -> bool {
        !matches!(self, Self::Fill)
    }
}

#[inline]
pub(super) fn fill_of(v: u32, fills: Option<&[u64]>, buckets: &BucketMap<'_>) -> u64 {
    fills.map_or_else(
        || {
            buckets
                .key_of(v)
                .expect("an active vertex has a fill bucket")
        },
        |fills| fills[v as usize],
    )
}

#[inline]
pub(super) fn set_fill_and_bucket(
    v: u32,
    new_fill: u64,
    graph: &EliminationGraph,
    fills: &mut Option<&mut [u64]>,
    buckets: &mut BucketMap<'_>,
    priority: FillPriority,
) {
    if let Some(fills) = fills.as_deref_mut() {
        fills[v as usize] = new_fill;
    }
    buckets.update(v, priority.key(new_fill, graph.degree(v) as u64));
}

/// Move every neighbour of the eliminated vertex to the bucket of its updated
/// score, in neighbour order. This is the eager half of the fill-based
/// samplers' bucket maintenance — a sampler cannot tolerate a stale key, since
/// a stale bucket biases which vertex gets sampled, not just which entry pops
/// first. Every neighbour is refiled even when its fill is unchanged, because
/// scores that depend on degree (`FillDegree`, `Relative`) still move when a
/// neighbour's degree changes.
pub(super) fn update_neighbours(
    affected: &mut FillAffected,
    graph: &EliminationGraph,
    nbrs: &[u32],
    buckets: &mut BucketMap<'_>,
    fills: &mut Option<&mut [u64]>,
    priority: FillPriority,
) {
    for &u in nbrs {
        if graph.active[u as usize] {
            let old_fill = fill_of(u, fills.as_deref(), buckets);
            let new_fill = affected.neighbour_fill(graph, u, old_fill);
            set_fill_and_bucket(u, new_fill, graph, fills, buckets, priority);
        }
    }
}

/// File one vertex in its starting bucket, and record its fill where the score
/// keeps it separately. Shared by the two ways the seeding loop below reaches a
/// vertex, so both file it identically.
#[inline]
pub(super) fn seed_bucket(
    graph: &EliminationGraph,
    v: u32,
    initial_fill: Option<&[u64]>,
    fill_scratch: &mut FillScratch,
    fills: &mut Option<&mut [u64]>,
    buckets: &mut BucketMap<'_>,
    priority: FillPriority,
) {
    let f = match initial_fill {
        Some(f) => f[v as usize],
        None => fill_scratch.fill_count_of(graph, v),
    };
    if let Some(fills) = fills.as_deref_mut() {
        fills[v as usize] = f;
    }
    buckets.insert(v, priority.key(f, graph.degree(v) as u64));
}

/// The vertices a seeding scan visits, in the order it visits them: the
/// caller's list of active vertices where it has one, and otherwise every
/// active vertex in index order, which is the order that list is in. Both
/// halves are concrete iterators, so the loops driven by this still
/// monomorphize.
fn seeding_order<'a>(
    graph: &'a EliminationGraph,
    active: Option<&'a [u32]>,
) -> impl Iterator<Item = u32> + 'a {
    let scan_to = if active.is_some() {
        0
    } else {
        graph.len() as u32
    };
    active
        .unwrap_or(&[])
        .iter()
        .copied()
        .chain((0..scan_to).filter(move |&v| graph.active[v as usize]))
}

/// htd-style min-fill elimination: priority = fill only (no secondary degree
/// or salt key), ties broken by random sampling from the full min-fill tie
/// set. A smaller `weights[v]` makes `v` more likely to be drawn.
///
/// `band` widens the tie set to every vertex whose fill is at most `band` above
/// the smallest; 0 is the exact minimum.
pub(in crate::elimination) fn eliminate_sampled_min_fill(
    graph: &mut EliminationGraph,
    draw: SampleDraw<'_>,
    sink: ElimSink<'_>,
    stop: ElimStop,
    seed: SampleSeed<'_>,
    scratch: &mut SampleScratch,
) -> ElimExit {
    eliminate_sampled_fill_based(graph, draw, sink, stop, seed, FillPriority::Fill, scratch)
}

/// Fill-plus-coefficient-times-degree elimination with weighted sampling from
/// the complete minimum-score tie set, or from a `band` above it.
pub(in crate::elimination) fn eliminate_sampled_fill_degree(
    graph: &mut EliminationGraph,
    draw: SampleDraw<'_>,
    sink: ElimSink<'_>,
    stop: ElimStop,
    seed: SampleSeed<'_>,
    degree_coefficient: i8,
    scratch: &mut SampleScratch,
) -> ElimExit {
    let priority = FillPriority::FillDegree {
        coefficient: degree_coefficient,
        live: graph.num_active as u64,
    };
    eliminate_sampled_fill_based(graph, draw, sink, stop, seed, priority, scratch)
}

/// Relative-fill elimination (`ceil(fill * RELATIVE_FILL_SCALE / degree.max(1))`)
/// with weighted sampling from the complete minimum-score tie set, or from a
/// `band` above it.
pub(in crate::elimination) fn eliminate_sampled_relative_fill(
    graph: &mut EliminationGraph,
    draw: SampleDraw<'_>,
    sink: ElimSink<'_>,
    stop: ElimStop,
    seed: SampleSeed<'_>,
    scratch: &mut SampleScratch,
) -> ElimExit {
    eliminate_sampled_fill_based(
        graph,
        draw,
        sink,
        stop,
        seed,
        FillPriority::Relative {
            scale: RELATIVE_FILL_SCALE,
        },
        scratch,
    )
}

fn eliminate_sampled_fill_based(
    graph: &mut EliminationGraph,
    draw: SampleDraw<'_>,
    mut sink: ElimSink<'_>,
    stop: ElimStop,
    seed: SampleSeed<'_>,
    priority: FillPriority,
    scratch: &mut SampleScratch,
) -> ElimExit {
    // No cheap mode here to degrade into, so the soft deadline is not this
    // core's to read.
    let SampleScratch {
        fill: fill_scratch,
        affected,
        buckets: bucket_storage,
        live_nbrs,
        fills: fill_store,
        ..
    } = scratch;
    if graph.should_promote_bitset() {
        graph.promote_bitset();
    }
    let n = graph.len();
    assert_eq!(draw.weights.len(), n);
    let uniform_mass = uniform_sampling_mass(draw.weights);
    fill_scratch.size_for(n);
    affected.size_for(n);
    // Plain min-fill already stores the current fill as the bucket key. Only
    // composite scores need a second array to recover the fill component.
    //
    // The entries are written for every active vertex by the seeding loop below
    // and read only at active vertices, so the store is grown to the graph and
    // left holding whatever the run before it wrote.
    let mut fills: Option<&mut [u64]> = if priority.tracks_fill_separately() {
        if fill_store.len() < n {
            fill_store.resize(n, 0);
        }
        Some(&mut fill_store[..n])
    } else {
        None
    };

    let mut buckets = BucketMap::with_weights(bucket_storage, draw.weights, uniform_mass);
    let mut setup_pacer = DeadlinePacer::new();
    for v in seeding_order(graph, seed.active) {
        debug_assert!(graph.active[v as usize]);
        if seed.initial_fill.is_none()
            && seed.abortable_setup
            && setup_pacer.due()
            && expired(seed.setup_deadline)
        {
            return ElimExit::DeadlineReached(Cutoff::Hard);
        }
        seed_bucket(
            graph,
            v,
            seed.initial_fill,
            fill_scratch,
            &mut fills,
            &mut buckets,
            priority,
        );
    }

    let mut rng = search_stream(draw.seed);
    let mut pacer = DeadlinePacer::new();

    while buckets.minimum().is_some() {
        if pacer.due() {
            if expired(stop.hard_deadline) {
                return ElimExit::DeadlineReached(Cutoff::Hard);
            }
            if graph.should_promote_bitset() {
                graph.promote_bitset();
            }
        }
        crate::meter::charge(SAMPLED_FILL_STEP_UNITS);
        let v = buckets
            .sample_min_band(draw.band, &mut rng)
            .expect("a live minimum has a tie set");
        // The drawn vertex's own fill, not the band's smallest: the simplicial
        // path below is only correct for a vertex that adds no fill edge, and a
        // band wider than 0 can draw one that does.
        let sampled_fill = fill_of(v, fills.as_deref(), &buckets);
        debug_assert_eq!(
            buckets.key_of(v),
            Some(priority.key(sampled_fill, graph.degree(v) as u64)),
            "bucket key of sampled vertex {v} drifted from its live fill and degree",
        );
        buckets.remove_vertex(v);

        let bag = take_bag(graph, v, live_nbrs);
        // Checked before the elimination: a run past the bound is discarded,
        // and the fill of a vertex over it can be the square of its bag.
        if exceeds_width_bound(bag.len(), stop.width_bound) {
            return ElimExit::WidthLimitExceeded;
        }
        // Recorded before the elimination below removes `v`, because the score
        // repair that follows reads the deadline and returns from the middle of
        // it. A return after the removal and before the record left `v` out of
        // the bags entirely, and the engine's residual bag does not catch it:
        // that bag holds what is still in the graph, which `v` no longer is.
        sink.record(v, bag);
        if sampled_fill == 0 {
            // N(v) is a clique: no fill edge is added, and each neighbour
            // loses the missing pairs it had with v alone.
            affected.prepare(graph, v, live_nbrs, false, None);
            graph.remove_without_fill_nbrs(v, live_nbrs);
            update_neighbours(
                affected,
                graph,
                live_nbrs,
                &mut buckets,
                &mut fills,
                priority,
            );
        } else {
            // `v` is recorded above, so it leaves the graph even on the
            // deadline exit below: the residual bag that exit builds holds
            // what is still in the graph, and `v` must not appear twice.
            if !affected.prepare(graph, v, live_nbrs, true, stop.hard_deadline) {
                graph.eliminate_with_nbrs(v, live_nbrs);
                return ElimExit::DeadlineReached(Cutoff::Hard);
            }
            graph.eliminate_prepared(v, live_nbrs, &affected.fill_edges());
            // Applying one delta is a bucket move, so this loop reads the
            // deadline on the pacer's stride.
            let mut delta_pacer = DeadlinePacer::new();
            while let Some((u, delta)) = affected.pop_delta(graph) {
                if delta_pacer.due() && expired(stop.hard_deadline) {
                    // The neighbour terms this run's last prepare left are
                    // never read now, and the scratch outlives the run, so
                    // they go back to zero here rather than at the next use.
                    affected.clear();
                    affected.clear_neighbours(graph, live_nbrs);
                    return ElimExit::DeadlineReached(Cutoff::Hard);
                }
                let old_fill = fill_of(u, fills.as_deref(), &buckets);
                debug_assert!(delta <= old_fill);
                let new_fill = old_fill.saturating_sub(delta);
                set_fill_and_bucket(u, new_fill, graph, &mut fills, &mut buckets, priority);
            }
            update_neighbours(
                affected,
                graph,
                live_nbrs,
                &mut buckets,
                &mut fills,
                priority,
            );
        }
    }

    ElimExit::Complete
}

/// htd-style min-degree elimination: priority = degree only, ties broken by
/// random sampling from the full min-degree tie set. `weights` biases the
/// sample and `band` widens the tie set by degree, both as in
/// `eliminate_sampled_min_fill`.
pub(in crate::elimination) fn eliminate_sampled_min_degree(
    graph: &mut EliminationGraph,
    draw: SampleDraw<'_>,
    mut sink: ElimSink<'_>,
    stop: ElimStop,
    active: Option<&[u32]>,
    scratch: &mut SampleScratch,
) -> ElimExit {
    // As in `eliminate_sampled_min_fill`: no cheap mode, so no soft deadline.
    let SampleScratch {
        buckets: bucket_storage,
        live_nbrs: nbrs_buf,
        degree_stale,
        ..
    } = scratch;
    let n = graph.len();
    assert_eq!(draw.weights.len(), n);
    let uniform_mass = uniform_sampling_mass(draw.weights);

    let mut buckets = BucketMap::with_weights(bucket_storage, draw.weights, uniform_mass);
    for v in seeding_order(graph, active) {
        debug_assert!(graph.active[v as usize]);
        buckets.insert(v, graph.degree(v) as u64);
    }

    // Lazy degree tracking — defer bucket update to sample time. The flags are
    // grown to the graph and left as the run before them wrote them: the
    // seeding above files every degree exactly, and the elimination marks every
    // vertex whose degree it changes, so a flag left set costs one comparison
    // that finds the filed degree already right and changes nothing.
    if degree_stale.len() < n {
        degree_stale.resize(n, false);
    }
    let degree_stale = &mut degree_stale[..n];
    let mut rng = search_stream(draw.seed);
    let mut pacer = DeadlinePacer::new();
    let mut clique_residual = false;

    while buckets.minimum().is_some() {
        if pacer.due() && expired(stop.hard_deadline) {
            return ElimExit::DeadlineReached(Cutoff::Hard);
        }
        let v = buckets
            .sample_min_band(draw.band, &mut rng)
            .expect("a live minimum has a tie set");
        let vi = v as usize;

        if degree_stale[vi] {
            let live_degree = graph.degree(v) as u64;
            degree_stale[vi] = false;
            let filed_degree = buckets
                .key_of(v)
                .expect("a sampled vertex has a degree bucket");
            if live_degree != filed_degree {
                buckets.update(v, live_degree);
                continue;
            }
        }

        buckets.remove_vertex(v);
        crate::meter::charge(SAMPLED_DEGREE_STEP_UNITS);
        let bag = take_bag(graph, v, nbrs_buf);
        // Checked before the elimination: a run past the bound is discarded,
        // and the fill of a vertex over it can be the square of its bag.
        if exceeds_width_bound(bag.len(), stop.width_bound) {
            return ElimExit::WidthLimitExceeded;
        }
        if !clique_residual && graph.is_residual_clique() {
            clique_residual = true;
        }
        if clique_residual {
            graph.remove_without_fill_nbrs(v, nbrs_buf);
        } else {
            graph.eliminate_with_nbrs(v, nbrs_buf);
        }
        sink.record(v, bag);

        for &u in nbrs_buf.iter() {
            degree_stale[u as usize] = true;
        }
    }

    ElimExit::Complete
}
