//! Shared execution machinery for elimination orders and portfolios.

mod components;

use std::time::Instant;

use super::Order;
use super::build_td::build_td_from_ranked_bags;
use super::execution::{self, Cutoff, ElimExit, ElimSteps, ElimStop};
use super::graph::EliminationGraph;
use super::greedy::{
    self, FillOptions, SampleDraw, SampleSeed, eliminate_min_degree, eliminate_min_fill,
    eliminate_min_fill_with, eliminate_sampled_fill_degree, eliminate_sampled_min_degree,
    eliminate_sampled_min_fill, eliminate_sampled_relative_fill,
};
use super::minimal_triangulation::{Reach, eliminate_cardinality_search};
use super::nested_dissection::eliminate_nested_dissection;
use super::prepared::RunConfig;
use super::preprocess::{Reduced, preprocess};
use crate::TreeDecomposition;
use crate::deadline::TwoStage;
use crate::rng::search_stream;

pub(super) use components::find_connected_components;

/// The usable result of one `(order, seed)` run.
///
/// Partial bags never cross this boundary as a [`TreeDecomposition`]. A
/// deadline can either complete them with a residual path construction or
/// report `DeadlineAborted`, depending on the caller's
/// `complete_on_deadline` setting. Both carry which cutoff stopped the run,
/// because a run stopped at the soft cutoff leaves the caller's remaining
/// hard-deadline time to spend and one stopped at the hard cutoff does not.
pub(crate) enum OrderRun {
    Completed(TreeDecomposition),
    CompletedAtDeadline(Cutoff, TreeDecomposition),
    DeadlineAborted(Cutoff),
    WidthAborted,
}

/// Graph + preprocessing result, shared across every order in a portfolio.
/// Graph construction and preprocessing are deterministic, so every order in
/// a portfolio can reuse this result rather than repeat that work.
pub(crate) struct Prebuilt {
    reduced: Reduced,
    prefix_max_bag: usize,
    /// Connected components of the preprocessed residual, reused by every
    /// portfolio candidate.
    components: Vec<Vec<u32>>,
    /// The active vertices of the preprocessed residual in index order, so that
    /// a candidate seeds its priority structure from the residual's vertices
    /// rather than scanning every index of the input graph.
    active: Vec<u32>,
    /// Initial fill count of each residual vertex. Computed on the first
    /// sampled min-fill run, then reused by later seeds.
    initial_fill: Option<Vec<u64>>,
    /// Bitset-promoted copy of `reduced.graph`, populated on the first
    /// whole-residual candidate whose core promotes at entry. Keeping
    /// `reduced.graph` sparse preserves exact behaviour for orders that do not
    /// promote, while later bitset-promoting candidates copy the flat bitset
    /// directly instead of cloning sparse rows and re-promoting every restart.
    promoted: Option<EliminationGraph>,
    /// A copy of the residual for the candidate currently running, kept from
    /// one candidate to the next so its buffers are refilled rather than
    /// allocated again. Only the whole-residual path uses it.
    work: Option<EliminationGraph>,
    /// The buffers each candidate runs in, kept for the same reason.
    scratch: RunScratch,
}

/// The graph-sized buffers a candidate works in, held by the caller so that
/// the candidates after it refill them rather than allocating a set each.
///
/// A portfolio spends most of a budget on short sampled runs over one
/// residual, and on a graph of a few thousand vertices a run's own buffers are
/// large enough for the allocator to map and unmap them every time.
pub(super) struct RunScratch {
    /// The per-vertex tie-break salt, redrawn for each seed.
    salt: Vec<u32>,
    /// What a sampled core works in, for the candidates that run one.
    sample: greedy::SampleScratch,
    /// The step each vertex was eliminated at, refilled by the run that builds
    /// a decomposition from it.
    rank: Vec<u32>,
    /// Cached component subgraphs, working copy, and per-component fill slices.
    components: components::ComponentScratch,
}

impl RunScratch {
    /// Buffers for no graph at all: every run sizes them to its own.
    pub(super) fn new() -> Self {
        Self {
            salt: Vec::new(),
            sample: greedy::SampleScratch::new(),
            rank: Vec::new(),
            components: components::ComponentScratch::new(),
        }
    }
}

/// Build the elimination representation and preprocess it once for reuse
/// across every order in a portfolio.
pub(crate) fn prebuild(input: &crate::Graph, soft_deadline: Option<Instant>) -> Prebuilt {
    let graph = EliminationGraph::from_edges(input.num_vertices, &input.edges);
    prebuilt_over(preprocess(graph, soft_deadline))
}

/// Build the elimination representation without the reductions, so that the
/// order eliminates every vertex.
pub(super) fn prebuild_unreduced(input: &crate::Graph) -> Prebuilt {
    let graph = EliminationGraph::from_edges(input.num_vertices, &input.edges);
    prebuilt_over(Reduced {
        graph,
        prefix: ElimSteps::default(),
    })
}

fn prebuilt_over(mut reduced: Reduced) -> Prebuilt {
    for bag in &mut reduced.prefix.bags {
        bag.sort_unstable();
    }
    let components = find_connected_components(&reduced.graph);
    let active = execution::active_vertices(&reduced.graph);
    let prefix_max_bag = reduced.prefix.bags.iter().map(Vec::len).max().unwrap_or(0);
    Prebuilt {
        reduced,
        prefix_max_bag,
        components,
        active,
        initial_fill: None,
        promoted: None,
        work: None,
        scratch: RunScratch::new(),
    }
}

impl Prebuilt {
    pub(super) fn prefix_exceeds(&self, bound: Option<u32>) -> bool {
        execution::exceeds_width_bound(self.prefix_max_bag, bound)
    }

    /// Number of active vertices in the preprocessed residual graph.
    pub(crate) fn num_active(&self) -> usize {
        self.reduced.graph.num_active
    }

    /// Number of edges in the preprocessed residual graph.
    pub(crate) fn num_residual_edges(&self) -> usize {
        self.reduced.graph.num_edges
    }

    /// Active vertices of the preprocessed residual in ascending global id order.
    pub(crate) fn active_vertices(&self) -> &[u32] {
        &self.active
    }

    /// The preprocessed residual as a standalone graph over `0..self.num_active()`,
    /// with local vertex `i` corresponding to `self.active_vertices()[i]`.
    ///
    /// Reads neighbours through `collect_live_nbrs_into` because preprocessing
    /// may have switched to bitset mode and left `adj` stale.
    pub(crate) fn residual_graph(&self) -> crate::Graph {
        let active = &self.active;
        let mut local_of = vec![u32::MAX; self.reduced.graph.len()];
        for (local, &global) in active.iter().enumerate() {
            local_of[global as usize] = local as u32;
        }
        let mut edges = Vec::with_capacity(self.reduced.graph.num_edges);
        let mut nbrs = Vec::new();
        for (local_u, &u) in active.iter().enumerate() {
            let local_u = local_u as u32;
            nbrs.clear();
            self.reduced.graph.collect_live_nbrs_into(u, &mut nbrs);
            for &v in &nbrs {
                if v > u {
                    let local_v = local_of[v as usize];
                    debug_assert_ne!(local_v, u32::MAX);
                    edges.push((local_u, local_v));
                }
            }
        }
        crate::Graph::new(active.len() as u32, edges)
    }

    /// Eliminations performed by preprocessing in forward order: `(vertex, bag)`,
    /// where `bag` is already sorted ascending and holds `vertex` together with
    /// its live neighbours at the moment it was eliminated.
    pub(crate) fn prefix_steps(
        &self,
    ) -> impl DoubleEndedIterator<Item = (u32, &[u32])> + ExactSizeIterator + '_ {
        debug_assert_eq!(
            self.reduced.prefix.bags.len(),
            self.reduced.prefix.rank_pairs.len()
        );
        self.reduced
            .prefix
            .rank_pairs
            .iter()
            .zip(&self.reduced.prefix.bags)
            .map(|(&(vertex, _step), bag)| (vertex, bag.as_slice()))
    }

    #[cfg(test)]
    pub(super) fn residual(&self) -> &EliminationGraph {
        &self.reduced.graph
    }

    #[cfg(test)]
    pub(super) fn prefix(&self) -> &ElimSteps {
        &self.reduced.prefix
    }

    #[cfg(test)]
    pub(super) fn components(&self) -> &[Vec<u32>] {
        &self.components
    }

    #[cfg(test)]
    pub(super) fn initial_fill(&self) -> Option<&[u64]> {
        self.initial_fill.as_deref()
    }

    #[cfg(test)]
    pub(super) fn has_promoted(&self) -> bool {
        self.promoted.is_some()
    }
}

/// An elimination order executed by the internal engine: any public [`Order`]
/// plus crate-internal sampling variants kept off the public enum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EngineOrder<'a> {
    Public(Order<'a>),
    RelativeFillSampled { weights: &'a [u32] },
}

impl<'a> From<Order<'a>> for EngineOrder<'a> {
    fn from(order: Order<'a>) -> Self {
        Self::Public(order)
    }
}

impl<'a> EngineOrder<'a> {
    fn tie_weights(self) -> Option<&'a [u32]> {
        match self {
            Self::Public(order) => order.tie_weights(),
            Self::RelativeFillSampled { weights } => Some(weights),
        }
    }

    fn with_tie_weights<'b>(self, weights: &'b [u32]) -> EngineOrder<'b>
    where
        'a: 'b,
    {
        match self {
            Self::Public(order) => EngineOrder::Public(order.with_tie_weights(weights)),
            Self::RelativeFillSampled { .. } => EngineOrder::RelativeFillSampled { weights },
        }
    }

    fn uses_salt(self) -> bool {
        match self {
            Self::Public(order) => order.uses_salt(),
            Self::RelativeFillSampled { .. } => false,
        }
    }

    fn tie_ranks(self) -> Option<&'a [u32]> {
        match self {
            Self::Public(order) => order.tie_ranks(),
            Self::RelativeFillSampled { .. } => None,
        }
    }

    fn vertex_weights(self) -> Option<&'a [u64]> {
        match self {
            Self::Public(order) => order.vertex_weights(),
            Self::RelativeFillSampled { .. } => None,
        }
    }

    fn with_vertex_weights<'b>(self, weights: &'b [u64]) -> EngineOrder<'b>
    where
        'a: 'b,
    {
        match self {
            Self::Public(order) => EngineOrder::Public(order.with_vertex_weights(weights)),
            Self::RelativeFillSampled { weights } => EngineOrder::RelativeFillSampled { weights },
        }
    }

    fn uses_initial_fill_cache(self) -> bool {
        match self {
            Self::Public(order) => order.uses_initial_fill_cache(),
            Self::RelativeFillSampled { .. } => true,
        }
    }

    fn promotes_bitset_at_start(self) -> bool {
        match self {
            Self::Public(order) => order.promotes_bitset_at_start(),
            Self::RelativeFillSampled { .. } => true,
        }
    }
}

/// One candidate run: which core to use, its RNG stream, and its cutoffs. It
/// travels unchanged from the portfolio down to the elimination
/// core, so a path that needs a variation — the per-component solver, with its
/// own seed and its own slice of the weights — re-points those fields and
/// passes the rest straight through.
#[derive(Clone, Copy)]
pub(crate) struct RunSpec<'a> {
    /// Which algorithmic core produces the elimination order, carrying the
    /// sampling weight if it is one that reads one.
    pub(crate) order: EngineOrder<'a>,
    /// Selects the RNG stream for salt and tie-set sampling.
    pub(crate) seed: u64,
    /// How far above the smallest score a sampled order's tie set reaches, in
    /// the units of the order's own score. 0 is the exact minimum; the
    /// non-sampling cores ignore it.
    pub(crate) sample_band: u64,
    /// Break min-degree ties by the order in which scores were updated.
    pub(crate) update_order_ties: bool,
    /// When the elimination must stop — handed to the core whole.
    pub(crate) stop: ElimStop,
    /// Whether a deadline stop must still leave a complete TD behind.
    pub(crate) complete_on_deadline: bool,
    /// An instant the run's setup honours: with one set, the fill counts a
    /// fill-based order seeds its buckets from are computed with the clock
    /// read between vertices, and a run whose setup reaches the instant
    /// reports the hard cutoff without eliminating. Without one the setup
    /// runs to completion.
    pub(crate) setup_deadline: Option<Instant>,
}

impl<'a> RunSpec<'a> {
    /// Build a `RunSpec` from the public `Order`, `RunConfig`, and resolved
    /// two-stage deadlines used by [`Prepared::run`](super::Prepared::run) and
    /// [`trace`](super::trace()).
    pub(super) fn from_public(
        order: Order<'a>,
        seed: u64,
        config: RunConfig,
        deadlines: TwoStage,
    ) -> Self {
        Self {
            order: order.into(),
            seed,
            sample_band: 0,
            update_order_ties: false,
            stop: ElimStop {
                soft_deadline: deadlines.soft,
                hard_deadline: deadlines.hard,
                width_bound: config.width_bound,
            },
            complete_on_deadline: config.complete_on_deadline,
            setup_deadline: if config.complete_on_deadline {
                None
            } else {
                deadlines.hard
            },
        }
    }
}

/// Run a single spec using a preprocessed graph. The first sampled min-fill
/// run populates its reusable fill-count cache; a run that eliminates on the
/// whole residual works on the copy kept for that, refreshed from the
/// residual first.
pub(crate) fn run_order_prebuilt(prebuilt: &mut Prebuilt, spec: RunSpec<'_>) -> OrderRun {
    // Cache initial fill counts on the first run that reads them. Every run on
    // the same residual starts from the same preprocessed graph, so the
    // initial per-vertex fill count is identical across runs and across the
    // orders that rank by fill plus a multiple of degree. Without this, each
    // restart of `MinFillSampled` / `FillDegreeSampled` (thousands per budget)
    // recomputed initial fill from scratch — dominating the entire time budget
    // before any elimination happened.
    if spec.order.uses_initial_fill_cache() && prebuilt.initial_fill.is_none() {
        let graph = &prebuilt.reduced.graph;
        // A setup deadline is the caller asking for the pass to stop at it,
        // whatever else the run promises. With none, the clock is read only
        // where the run may come back without a decomposition, which is what
        // lets the stop flag end a pass that would otherwise run to the end.
        let abortable = spec.setup_deadline.is_some() || !spec.complete_on_deadline;
        // The pass is charged as it always was: with no setup deadline and a
        // bitset to count from, the count is taken straight off the bitset,
        // which is what `FillScratch` would choose and does not charge here.
        let fill = if spec.setup_deadline.is_none() && graph.bitset_words > 0 {
            greedy::initial_fill(graph, None, abortable, |vertex| {
                graph.fill_count_of_bs(vertex)
            })
        } else {
            let mut scratch = greedy::FillScratch::new(graph.len());
            greedy::initial_fill(graph, spec.setup_deadline, abortable, |vertex| {
                scratch.fill_count_of(graph, vertex)
            })
        };
        let Some(fill) = fill else {
            return OrderRun::DeadlineAborted(Cutoff::Hard);
        };
        prebuilt.initial_fill = Some(fill);
    }
    // The per-component path only reads the residual: it eliminates on the
    // component subgraphs it builds from it. Copying the residual for it would
    // be a graph-sized allocation per candidate that nothing writes to.
    if prebuilt.components.len() > 1 {
        let scratch = &mut prebuilt.scratch;
        draw_salt(
            &mut scratch.salt,
            prebuilt.reduced.graph.len(),
            spec.order,
            spec.seed,
        );
        return components::run_order_per_component(
            &prebuilt.reduced.graph,
            &prebuilt.reduced.prefix,
            &prebuilt.components,
            prebuilt.initial_fill.as_deref(),
            spec,
            scratch,
        );
    }
    // Refresh the working copy of the residual, or take the first one. Keeping
    // it between candidates means the copy refills buffers it already has
    // instead of allocating a row per vertex on every run.
    let residual = &prebuilt.reduced.graph;
    let source = if spec.order.promotes_bitset_at_start() && residual.should_promote_bitset() {
        prebuilt.promoted.get_or_insert_with(|| {
            let mut promoted = residual.clone();
            promoted.promote_bitset();
            promoted
        })
    } else {
        residual
    };
    let work = match &mut prebuilt.work {
        Some(work) => {
            // Charge from `residual` rather than `source` so metered runs stay
            // identical to cloning the unpromoted residual and promoting inside
            // the core.
            crate::meter::charge(
                (2 * residual.len() as u64)
                    .saturating_add(2 * residual.num_edges as u64)
                    .saturating_add(residual.bitset.len() as u64 / 2),
            );
            work.clone_from(source);
            work
        }
        slot => slot.insert(source.clone()),
    };
    run_order_on_residual(
        work,
        &prebuilt.reduced.prefix,
        &prebuilt.components,
        prebuilt.initial_fill.as_deref(),
        Some(&prebuilt.active),
        spec,
        &mut prebuilt.scratch,
    )
}

/// Run one order over the whole of `graph`, unsplit, and return its bags in
/// the order eliminated (each vertex first, then its neighbours when it
/// went), how it ended, and the vertices a cutoff left where the run
/// completes after one.
pub(super) fn run_traced(
    graph: &mut EliminationGraph,
    spec: RunSpec<'_>,
) -> (Vec<Vec<u32>>, ElimExit, Vec<u32>) {
    let mut salt = Vec::new();
    draw_salt(&mut salt, graph.len(), spec.order, spec.seed);
    let (steps, exit, residual) = run_elimination_raw(
        graph,
        &ElimSteps::default(),
        &salt,
        SampleSeed::default(),
        spec,
        &mut greedy::SampleScratch::new(),
    );
    (steps.bags, exit, residual)
}

/// Draw the per-vertex tie-break salt one run works from into `salt`, which
/// keeps its storage from the run before, or leave it empty for an order that
/// never reads one: a sampled order draws ties from its own stream and does
/// not read the salt.
///
/// The update-order min-degree variant does not read the salt, but keeping it
/// here avoids another representation in component remapping.
fn draw_salt(salt: &mut Vec<u32>, n: usize, order: EngineOrder<'_>, seed: u64) {
    salt.clear();
    if !order.uses_salt() {
        return;
    }
    if let Some(ranks) = order.tie_ranks() {
        salt.extend_from_slice(ranks);
        return;
    }
    let mut rng = search_stream(seed);
    salt.extend((0..n).map(|_| rng.next_u32()));
}

/// Run elimination on an already-preprocessed residual and return the raw bags
/// and rank_pairs (in the graph's own vertex indices).
///
/// The one place that maps an [`Order`] onto an elimination core — both the
/// whole-residual and per-component callers go through it. Neither gets a
/// `OrderRun` back — the whole-residual caller runs `finalize` on the raw
/// output, the per-component caller first translates component-local indices
/// back to originals and concatenates into the global flat list that
/// `build_td_from_ranked_bags` consumes.
///
/// `seed` carries the caller's cached per-vertex fill count for this exact
/// graph (read by the fill-based sampling cores; a component run remaps the
/// counts into its local numbering) and the caller's list of `graph`'s active
/// vertices in index order (which the sampling cores seed their buckets from;
/// without one they scan every index instead).
fn run_elimination_raw(
    graph: &mut EliminationGraph,
    prefix: &ElimSteps,
    salt: &[u32],
    seed: SampleSeed<'_>,
    spec: RunSpec<'_>,
    scratch: &mut greedy::SampleScratch,
) -> (ElimSteps, ElimExit, Vec<u32>) {
    // The run continues from what preprocessing already eliminated; it records
    // only its own steps, numbered after the prefix's, and the two are joined
    // once it has something to build. Deferring the prefix copy avoids
    // allocating it on runs that abort.
    let mut steps = ElimSteps::after(prefix);
    let sampled_draw = |weights| SampleDraw {
        weights,
        band: spec.sample_band,
        seed: spec.seed,
    };
    let sampled_stop = ElimStop {
        soft_deadline: None,
        ..spec.stop
    };
    let sampled_seed = SampleSeed {
        abortable_setup: spec.setup_deadline.is_some() || !spec.complete_on_deadline,
        setup_deadline: spec.setup_deadline,
        ..seed
    };
    let exit = match spec.order {
        EngineOrder::Public(order) => match order {
            Order::MinFill | Order::MinFillRanked { .. } | Order::MinFillWeighted { .. } => {
                let options = FillOptions {
                    weights: order.vertex_weights(),
                    ranked_tail: order.ranks_its_tail(),
                };
                eliminate_min_fill_with::<false>(graph, salt, options, steps.sink(), spec.stop)
            }
            Order::Ranked { .. } => {
                let mut order = execution::active_vertices(graph);
                order.sort_unstable_by_key(|&v| (salt[v as usize], v));
                let mut sink = steps.sink();
                execution::eliminate_in_order(graph, order, &mut sink, spec.stop)
            }
            Order::RelativeFill => eliminate_min_fill::<true>(graph, salt, steps.sink(), spec.stop),
            Order::MinDegree => {
                eliminate_min_degree(graph, salt, spec.update_order_ties, steps.sink(), spec.stop)
            }
            Order::MinFillSampled { weights } => eliminate_sampled_min_fill(
                graph,
                sampled_draw(weights),
                steps.sink(),
                sampled_stop,
                sampled_seed,
                scratch,
            ),
            Order::MinDegreeSampled { weights } => eliminate_sampled_min_degree(
                graph,
                sampled_draw(weights),
                steps.sink(),
                sampled_stop,
                seed.active,
                scratch,
            ),
            Order::FillDegreeSampled {
                weights,
                degree_coefficient,
            } => eliminate_sampled_fill_degree(
                graph,
                sampled_draw(weights),
                steps.sink(),
                sampled_stop,
                sampled_seed,
                degree_coefficient,
                scratch,
            ),
            Order::NestedDissection => eliminate_nested_dissection(
                graph,
                salt,
                spec.seed,
                steps.sink(),
                spec.stop,
                spec.complete_on_deadline,
            ),
            Order::MinimalTriangulation => {
                eliminate_cardinality_search(graph, Reach::LowerPaths, steps.sink(), spec.stop)
            }
            Order::MaximumCardinality => {
                eliminate_cardinality_search(graph, Reach::Neighbours, steps.sink(), spec.stop)
            }
        },
        EngineOrder::RelativeFillSampled { weights } => eliminate_sampled_relative_fill(
            graph,
            sampled_draw(weights),
            steps.sink(),
            sampled_stop,
            sampled_seed,
            scratch,
        ),
    };
    let residual = if spec.complete_on_deadline && matches!(exit, ElimExit::DeadlineReached(_)) {
        execution::active_vertices(graph)
    } else {
        Vec::new()
    };
    (steps, exit, residual)
}

/// Run one order over a preprocessed residual the caller owns.
///
/// The graph is eliminated on and comes back spent, so a caller running one
/// candidate after another hands in a working copy it refreshes rather than a
/// fresh one each time.
pub(super) fn run_order_on_residual(
    graph: &mut EliminationGraph,
    prefix: &ElimSteps,
    components: &[Vec<u32>],
    initial_fill: Option<&[u64]>,
    active: Option<&[u32]>,
    spec: RunSpec<'_>,
    scratch: &mut RunScratch,
) -> OrderRun {
    let n = graph.len();
    draw_salt(&mut scratch.salt, n, spec.order, spec.seed);

    // Solve each connected component independently. Components arise
    // naturally after preprocessing removes low-degree vertices.
    if components.len() > 1 {
        return components::run_order_per_component(
            graph,
            prefix,
            components,
            initial_fill,
            spec,
            scratch,
        );
    }

    // Only the whole-residual path checks this: the per-component path
    // re-indexes each component and remaps the weight alongside, so its
    // lengths are its own business.
    if let Some(weights) = spec.order.tie_weights() {
        assert_eq!(
            weights.len(),
            n,
            "sampling weight count must match vertex count"
        );
    }

    let (steps, exit, residual) = run_elimination_raw(
        graph,
        prefix,
        &scratch.salt,
        SampleSeed {
            initial_fill,
            active,
            ..SampleSeed::default()
        },
        spec,
        &mut scratch.sample,
    );
    finalize(
        prefix,
        steps,
        n,
        exit,
        spec.complete_on_deadline,
        residual,
        &mut scratch.rank,
    )
}

/// Bag `vertices` as one more entry of `bags`, whose first entry stands at
/// step `base`.
fn append_residual_bag(
    vertices: impl IntoIterator<Item = u32>,
    base: usize,
    bags: &mut Vec<Vec<u32>>,
    rank: &mut [u32],
) {
    let vertices: Vec<u32> = vertices.into_iter().collect();
    if vertices.is_empty() {
        return;
    }
    let bag_index = (base + bags.len()) as u32;
    for &vertex in &vertices {
        rank[vertex as usize] = bag_index;
    }
    bags.push(vertices);
}

/// How a run that has nothing to build ended, or `None` for one that has.
fn aborted(exit: ElimExit, complete_on_deadline: bool) -> Option<OrderRun> {
    match exit {
        ElimExit::WidthLimitExceeded => Some(OrderRun::WidthAborted),
        ElimExit::DeadlineReached(cutoff) if !complete_on_deadline => {
            Some(OrderRun::DeadlineAborted(cutoff))
        }
        ElimExit::Complete | ElimExit::DeadlineReached(_) => None,
    }
}

fn finalize(
    prefix: &ElimSteps,
    mut tail: ElimSteps,
    n: usize,
    exit: ElimExit,
    complete_on_deadline: bool,
    residual: Vec<u32>,
    rank: &mut Vec<u32>,
) -> OrderRun {
    if let Some(run) = aborted(exit, complete_on_deadline) {
        return run;
    }
    // The decomposition is built by reading a rank for every vertex, including
    // the ones no step covers, so this one is refilled rather than left as the
    // run before it wrote it.
    crate::meter::charge(n as u64);
    rank.clear();
    rank.resize(n, u32::MAX);
    for &(v, r) in prefix.rank_pairs.iter().chain(&tail.rank_pairs) {
        rank[v as usize] = r as u32;
    }
    let base = prefix.next_step();
    append_residual_bag(residual, base, &mut tail.bags, rank);
    finish_after(prefix, tail.bags, rank, exit, complete_on_deadline)
}

/// Build the decomposition from the prefix's bags followed by `tail`, whose
/// first entry stands at the step after the prefix's last. A run that
/// aborted has nothing to build and returns before the prefix is copied.
fn finish_after(
    prefix: &ElimSteps,
    tail: Vec<Vec<u32>>,
    rank: &[u32],
    exit: ElimExit,
    complete_on_deadline: bool,
) -> OrderRun {
    if let Some(run) = aborted(exit, complete_on_deadline) {
        return run;
    }
    let mut bags = Vec::with_capacity(prefix.bags.len() + tail.len());
    bags.extend(prefix.bags.iter().cloned());
    bags.extend(tail);
    finish(bags, rank, exit, complete_on_deadline)
}

fn finish(
    bags: Vec<Vec<u32>>,
    rank: &[u32],
    exit: ElimExit,
    complete_on_deadline: bool,
) -> OrderRun {
    match exit {
        ElimExit::Complete => OrderRun::Completed(build_td_from_ranked_bags(bags, rank)),
        ElimExit::DeadlineReached(cutoff) if complete_on_deadline => {
            OrderRun::CompletedAtDeadline(cutoff, build_td_from_ranked_bags(bags, rank))
        }
        ElimExit::DeadlineReached(cutoff) => OrderRun::DeadlineAborted(cutoff),
        ElimExit::WidthLimitExceeded => OrderRun::WidthAborted,
    }
}
