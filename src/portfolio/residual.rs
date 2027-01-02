//! Classifies the preprocessed residual against the portfolio schedule and
//! projects or stitches decompositions between the residual and raw graphs.
//!
//! Hides Helly rooted-depth indexing, residual edge verification, and
//! reverse-prefix reattachment behind [`Residual`], [`project_to_residual`],
//! [`stitch_prefix_back`], and [`rooted_bag_depths`].

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use crate::deadline::remaining;
use crate::decomposition;
use crate::elimination::Order;
use crate::elimination::engine;
use crate::{Graph, TdBag, TreeDecomposition};

use super::config::{self, RESIDUAL_SURGERY_RATE_PER_MS};

pub(super) fn is_min_degree_variant(order: Order<'_>) -> bool {
    matches!(order, Order::MinDegree | Order::MinDegreeSampled { .. })
}

pub(super) fn is_min_fill_variant(order: Order<'_>) -> bool {
    matches!(
        order,
        Order::MinFill
            | Order::MinFillRanked { .. }
            | Order::MinFillSampled { .. }
            | Order::MinFillWeighted { .. }
    )
}

/// How the residual left after preprocessing stands against the schedule rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Residual {
    /// At or below [`config::MAX_RESIDUAL_FOR_FULL_SCHEDULE`] vertices, or
    /// above it with a min-fill pass the budget can hold enough of. The whole
    /// schedule is open to it: every initial order, the diverse pass, the
    /// hedge, and sampled min-fill restarts.
    Ordinary,
    /// A min-fill pass does not fit the whole schedule, but the budget holds
    /// the paced one: either the residual is at or below the limit from
    /// [`config::PortfolioConfig::with_expensive_orders_up_to`], or it is above
    /// the limit and the budget pays for a pass there; see
    /// [`Residual::paced_above_the_limit`].
    Admitted,
    /// Past that limit, on a budget that does not hold a paced min-fill pass:
    /// min-degree candidates and sampled min-degree restarts, and nothing else
    /// this classification chooses.
    Large,
}

impl Residual {
    /// The class as far as the sizes settle it before any candidate has run.
    pub(super) fn from_size(active: usize, limit: usize) -> Option<Self> {
        if active > limit {
            Some(Residual::Large)
        } else if active <= config::MAX_RESIDUAL_FOR_FULL_SCHEDULE {
            Some(Residual::Ordinary)
        } else {
            None
        }
    }

    /// The class in the band the sizes leave open, once the first candidate has
    /// priced one min-fill pass over the residual at `min_fill`.
    pub(super) fn from_measurement(min_fill: Duration, soft_deadline: Option<Instant>) -> Self {
        if budget_holds_passes(min_fill, soft_deadline, config::FULL_SCHEDULE_PASSES) {
            Residual::Ordinary
        } else {
            Residual::Admitted
        }
    }

    /// Whether a residual past the caller's limit runs the paced schedule after
    /// all, priced from the same first candidate.
    pub(super) fn paced_above_the_limit(
        min_fill: Duration,
        soft_deadline: Option<Instant>,
    ) -> Self {
        if budget_holds_passes(min_fill, soft_deadline, config::PACED_SCHEDULE_PASSES) {
            Residual::Admitted
        } else {
            Residual::Large
        }
    }
}

/// Whether the time the soft deadline has left holds `passes` min-fill passes
/// over the residual, one pass costing `min_fill`.
fn budget_holds_passes(min_fill: Duration, soft_deadline: Option<Instant>, passes: f64) -> bool {
    match soft_deadline {
        Some(soft) => min_fill <= remaining(soft).div_f64(passes),
        None => false,
    }
}

/// What one min-fill pass over the residual is expected to cost, from what the
/// portfolio's first candidate cost on this machine.
pub(super) fn min_fill_estimate(first: Order<'_>, cost: Duration) -> Duration {
    if is_min_fill_variant(first) {
        cost
    } else {
        cost.mul_f64(config::MIN_FILL_COST_MULTIPLE)
    }
}

/// A decomposition projected onto the preprocessed residual graph, compacted
/// and verified to cover every residual edge.
pub(super) struct ResidualProjection {
    pub(super) graph: Graph,
    pub(super) decomposition: TreeDecomposition,
}

/// Effective vertex count for residual-aware closing passes: the preprocessed
/// residual size when reductions removed at least one vertex and left a
/// non-empty core, otherwise the raw graph's vertex count.
pub(super) fn residual_vertex_count(graph: &Graph, prebuilt: &engine::Prebuilt) -> u32 {
    let active = prebuilt.num_active();
    if active > 0 && active < graph.num_vertices() as usize {
        active as u32
    } else {
        graph.num_vertices()
    }
}

/// Estimated time for projecting `best` onto `prebuilt`'s residual graph and
/// stitching a modified residual decomposition back onto `raw_graph`.
///
/// Covers building the residual graph, hash-projection, two compactions,
/// residual edge coverage checking, and prefix stitching.
pub(super) fn residual_surgery_cost(
    best: &TreeDecomposition,
    prebuilt: &engine::Prebuilt,
    raw_graph: &Graph,
) -> Duration {
    let work = (raw_graph.num_vertices() as u64)
        .saturating_add(prebuilt.num_residual_edges() as u64)
        .saturating_add(best.total_bag_size() as u64);
    Duration::from_millis(work / RESIDUAL_SURGERY_RATE_PER_MS)
}

/// Depth of every bag from the root of its component, and for every mapped
/// vertex id in `0..num_vertices` the shallowest bag holding it.
pub(super) fn rooted_bag_depths(
    td: &TreeDecomposition,
    num_vertices: usize,
    extra_depth_capacity: usize,
    map_vertex: impl Fn(u32) -> usize,
) -> (Vec<u32>, Vec<usize>) {
    let num_bags = td.bags().len();
    let mut depth = Vec::with_capacity(num_bags + extra_depth_capacity);
    depth.resize(num_bags, u32::MAX);
    let mut shallowest = vec![usize::MAX; num_vertices];
    let mut queue = VecDeque::new();
    for start in 0..num_bags {
        if depth[start] != u32::MAX {
            continue;
        }
        depth[start] = 0;
        queue.push_back(start);
        while let Some(bag) = queue.pop_front() {
            for &vertex in td.bags()[bag].vertices() {
                let mapped = map_vertex(vertex);
                if shallowest[mapped] == usize::MAX {
                    shallowest[mapped] = bag;
                }
            }
            for &neighbour in &td.adjacency()[bag] {
                if depth[neighbour] == u32::MAX {
                    depth[neighbour] = depth[bag] + 1;
                    queue.push_back(neighbour);
                }
            }
        }
    }
    (depth, shallowest)
}

/// Project `best` onto the active vertices of `prebuilt`'s preprocessed
/// residual graph, compact subsumed projected bags, and verify in
/// `O(total_bag_size_res + num_bags_res + m_res)` that every edge of the
/// residual (including fill edges added by series and almost-simplicial rules)
/// is covered by some projected bag.
///
/// Returns `None` when preprocessing left no proper non-empty residual or when
/// any residual edge is uncovered, allowing the caller to fall back safely to
/// `raw_graph`.
pub(super) fn project_to_residual(
    best: &TreeDecomposition,
    prebuilt: &engine::Prebuilt,
    raw_graph: &Graph,
) -> Option<ResidualProjection> {
    let active = prebuilt.active_vertices();
    if active.is_empty() || active.len() >= raw_graph.num_vertices() as usize {
        return None;
    }
    crate::meter::charge(best.total_bag_size() as u64);
    let residual_graph = prebuilt.residual_graph();
    let projection = best.project(active).ok()?;
    let (projected, local_to_original) = projection.into_parts();
    debug_assert_eq!(local_to_original.as_slice(), active);
    // Eliminated vertices often leave redundant small bags after projection;
    // compacting preserves coverage and RIP while shrinking the residual tree.
    let projected = decomposition::vertex_rebuild::compact(projected);
    if !projected.covers_edges(&residual_graph) {
        return None;
    }
    projected.debug_validate(&residual_graph);
    Some(ResidualProjection {
        graph: residual_graph,
        decomposition: projected,
    })
}

/// Lift a valid decomposition `residual_td` of `prebuilt`'s residual graph
/// back to `raw_graph` by unmapping active vertex ids, reattaching every
/// preprocessing bag in reverse elimination order, and compacting subsumed
/// adjacent bags.
///
/// Each eliminated vertex's live neighbours form a clique in the graph left
/// immediately after its elimination, so by Helly's theorem on rooted trees the
/// deepest root-most holder across those neighbours holds all of them.
pub(super) fn stitch_prefix_back(
    residual_td: TreeDecomposition,
    prebuilt: &engine::Prebuilt,
    raw_graph: &Graph,
) -> TreeDecomposition {
    let active = prebuilt.active_vertices();
    let num_vertices = raw_graph.num_vertices() as usize;
    let res_bag_count = residual_td.bags().len();
    let prefix_len = prebuilt.prefix_steps().len();

    let (mut depth, mut shallowest) =
        rooted_bag_depths(&residual_td, num_vertices, prefix_len, |local_v| {
            active[local_v as usize] as usize
        });

    let mut edges: Vec<(usize, usize)> = Vec::with_capacity(res_bag_count + prefix_len);
    edges.extend(residual_td.tree_edges());
    let mut bags = residual_td.into_bags();
    for bag in &mut bags {
        bag.relabel_ascending(|local_v| active[local_v as usize]);
    }
    bags.reserve(prefix_len);

    for (vertex, prefix_bag) in prebuilt.prefix_steps().rev() {
        let new_bag_idx = bags.len();
        let host = prefix_bag
            .iter()
            .copied()
            .filter(|&u| u != vertex)
            .map(|u| shallowest[u as usize])
            .max_by_key(|&bag_idx| {
                debug_assert_ne!(bag_idx, usize::MAX, "neighbour not yet present in TD");
                depth[bag_idx]
            });
        if let Some(host) = host {
            debug_assert!(
                prefix_bag
                    .iter()
                    .filter(|&&u| u != vertex)
                    .all(|u| bags[host].vertices().binary_search(u).is_ok()),
                "host bag {host} missing neighbour of eliminated vertex {vertex}"
            );
            depth.push(depth[host] + 1);
            edges.push((host, new_bag_idx));
        } else {
            depth.push(0);
        }
        debug_assert_eq!(
            shallowest[vertex as usize],
            usize::MAX,
            "eliminated vertex {vertex} already present in TD"
        );
        shallowest[vertex as usize] = new_bag_idx;
        bags.push(TdBag::already_sorted(prefix_bag.to_vec()));
    }

    let stitched = TreeDecomposition::from_trusted_bags(raw_graph, bags, edges)
        .expect("reverse-prefix stitching produces in-range bag indices");
    crate::meter::charge(stitched.total_bag_size() as u64);
    let compacted = decomposition::vertex_rebuild::compact(stitched);
    compacted.debug_validate(raw_graph);
    compacted
}
