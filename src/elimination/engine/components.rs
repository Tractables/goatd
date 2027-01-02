//! Connected-component discovery, cached re-indexed component subgraphs, and
//! per-component elimination stitching for [`super::Prebuilt`].

use std::collections::VecDeque;

use super::{
    OrderRun, RunScratch, RunSpec, append_residual_bag, finish_after, run_elimination_raw,
};
use crate::elimination::execution::{Cutoff, ElimExit, ElimSteps, ElimStop};
use crate::elimination::graph::EliminationGraph;
use crate::elimination::greedy::SampleSeed;

/// Component-level subgraph cache and scratch state, held opaquely inside
/// [`RunScratch`].
pub(super) struct ComponentScratch {
    /// Where each vertex of a component stands in that component's own
    /// numbering, while that component's subgraph is being built.
    local_of: Vec<u32>,
    /// Each component's subgraph in the component's own numbering, with the
    /// meter units its construction charged, built the first time a candidate
    /// reaches that component and read by every later one. The components and
    /// the residual they are cut from are both fixed for the graph, so the
    /// subgraphs are too.
    component_graphs: Vec<Option<(EliminationGraph, u64)>>,
    /// The copy the component currently being solved is eliminated on,
    /// refreshed from that component's subgraph. Components are solved one
    /// after another, so one copy serves them all, and keeping it means a
    /// refresh refills buffers it already has.
    component_work: Option<EliminationGraph>,
    /// The residual's initial fill counts in each component's own numbering,
    /// derived from the counts the first fill-based candidate computed. The
    /// counts and the components are both fixed for the graph, so every later
    /// candidate reads the same vectors rather than building its own.
    component_fill: Option<Vec<Vec<u64>>>,
    /// Reusable component-local salt and weight slices across components and
    /// restarts.
    sub_salt: Vec<u32>,
    sub_weight: Vec<u32>,
    sub_vertex_weight: Vec<u64>,
}

impl ComponentScratch {
    pub(super) fn new() -> Self {
        Self {
            local_of: Vec::new(),
            component_graphs: Vec::new(),
            component_work: None,
            component_fill: None,
            sub_salt: Vec::new(),
            sub_weight: Vec::new(),
            sub_vertex_weight: Vec::new(),
        }
    }
}

/// BFS connected-component finder on the active residual. Returns one Vec<u32>
/// per component; each vec contains the original vertex ids in ascending order,
/// so component-local indices preserve global vertex-id tie-breaking.
/// Uses `collect_live_nbrs_into` (bitset-aware): after `preprocess` runs
/// `eliminate_with_nbrs_bs`, `adj` is no longer maintained and reading it
/// directly would produce stale neighbour lists (missing fill edges, extra
/// eliminated entries) and partition the graph incorrectly.
pub(in crate::elimination) fn find_connected_components(graph: &EliminationGraph) -> Vec<Vec<u32>> {
    let n = graph.len();
    let mut visited = vec![false; n];
    let mut components: Vec<Vec<u32>> = Vec::new();
    let mut nbrs_buf: Vec<u32> = Vec::new();
    // One queue for every component: the walk below drains it, so a residual
    // of many small components does not allocate one each.
    let mut queue: VecDeque<u32> = VecDeque::new();
    for start in 0..n {
        if !graph.active[start] || visited[start] {
            continue;
        }
        let mut comp: Vec<u32> = Vec::new();
        visited[start] = true;
        queue.push_back(start as u32);
        while let Some(v) = queue.pop_front() {
            comp.push(v);
            nbrs_buf.clear();
            graph.collect_live_nbrs_into(v, &mut nbrs_buf);
            for &u in &nbrs_buf {
                let ui = u as usize;
                if graph.active[ui] && !visited[ui] {
                    visited[ui] = true;
                    queue.push_back(u);
                }
            }
        }
        comp.sort_unstable();
        components.push(comp);
    }
    components
}

/// Build or reuse a connected component's subgraph in component-local
/// numbering, charging the meter what the original construction spent.
fn component_subgraph<'a>(
    graph: &EliminationGraph,
    comp: &[u32],
    local_of: &mut [u32],
    nbrs_buf: &mut Vec<u32>,
    slot: &'a mut Option<(EliminationGraph, u64)>,
) -> &'a EliminationGraph {
    // The residual and the components are the same on every candidate, so
    // each component's subgraph is built once and the candidates after it
    // copy that one. Building it charged the meter per vertex of the
    // component; charging the same total here, where the construction
    // stood, leaves a candidate that copies the subgraph having spent what
    // a candidate that built it spent, at every point that reads a pacer
    // or the deadline.
    match slot {
        Some((pristine, units)) => {
            crate::meter::charge(*units);
            pristine
        }
        slot => {
            let spent_before = crate::meter::units_spent();
            for (i, &v) in comp.iter().enumerate() {
                local_of[v as usize] = i as u32;
            }
            // Extract component edges in local indexing (bitset-aware: adj
            // may be stale after preprocess). The `u > v` test emits each
            // edge from its lower endpoint alone, so the list holds every
            // edge once and no self-loop — neighbours from `adj` may not be
            // sorted, so `from_unique_edges` avoids testing each edge against
            // the growing row.
            let mut comp_edges: Vec<(u32, u32)> = Vec::new();
            for &v in comp {
                nbrs_buf.clear();
                graph.collect_live_nbrs_into(v, nbrs_buf);
                for &u in nbrs_buf.iter() {
                    if u > v {
                        comp_edges.push((local_of[v as usize], local_of[u as usize]));
                    }
                }
            }
            let built = EliminationGraph::from_unique_edges(comp.len() as u32, &comp_edges);
            let units = crate::meter::units_spent().saturating_sub(spent_before);
            &slot.insert((built, units)).0
        }
    }
}

/// Solve the preprocessed residual one connected component at a time, then
/// stitch all bags (prefix + per-component) into a single flat list and run
/// `build_td_from_ranked_bags`. Components are vertex-disjoint (guaranteed by
/// connectivity), so each vertex is eliminated exactly once and `global_rank`
/// is written without conflicts.
///
/// Key invariant: prefix bags use original vertex ids; per-component bags use
/// component-local ids that must be translated back to originals before
/// appending to `all_bags`.
///
/// `graph` is the preprocessed residual, read for its neighbour lists and
/// never eliminated on: each component is eliminated on a copy of the subgraph
/// built from it below, which the scratch keeps from one candidate to the next.
pub(super) fn run_order_per_component(
    graph: &EliminationGraph,
    prefix: &ElimSteps,
    components: &[Vec<u32>],
    initial_fill: Option<&[u64]>,
    spec: RunSpec<'_>,
    scratch: &mut RunScratch,
) -> OrderRun {
    let n = graph.len();
    let RunScratch {
        salt,
        sample,
        rank: global_rank,
        components: comp_scratch,
    } = scratch;
    // Each component's slice of the residual's fill counts, built on the first
    // candidate that has counts to slice and read by every later one.
    let component_fill = initial_fill.map(|fill| {
        comp_scratch
            .component_fill
            .get_or_insert_with(|| {
                components
                    .iter()
                    .map(|comp| comp.iter().map(|&vertex| fill[vertex as usize]).collect())
                    .collect()
            })
            .as_slice()
    });
    // The decomposition is built by reading a rank for every vertex, including
    // the ones no component covers, so this one is refilled rather than left as
    // the run before it wrote it.
    crate::meter::charge(n as u64);
    global_rank.clear();
    global_rank.resize(n, u32::MAX);

    // Prefix ranks: (vertex, step) where step == bag index.
    for &(v, s) in &prefix.rank_pairs {
        global_rank[v as usize] = s as u32;
    }

    // The bags after the prefix's; the prefix is put in front of them once
    // there is a decomposition to build.
    let base = prefix.next_step();
    let mut all_bags: Vec<Vec<u32>> = Vec::new();
    let local_of = &mut comp_scratch.local_of;
    // Written for every vertex of a component before that component's subgraph
    // is built, and read only at vertices of the same component, so whatever an
    // earlier run left in it is never read.
    if local_of.len() < n {
        local_of.resize(n, u32::MAX);
    }
    if comp_scratch.component_graphs.len() != components.len() {
        comp_scratch.component_graphs.clear();
        comp_scratch
            .component_graphs
            .resize_with(components.len(), || None);
    }
    let mut nbrs_buf: Vec<u32> = Vec::new();
    // Components after a soft-cutoff stop run against the hard deadline alone,
    // so `stop` changes once and applies to every later component.
    let mut stop = spec.stop;
    let mut soft_cutoff_passed = false;

    for (comp_idx, comp) in components.iter().enumerate() {
        let pristine = component_subgraph(
            graph,
            comp,
            local_of,
            &mut nbrs_buf,
            &mut comp_scratch.component_graphs[comp_idx],
        );

        // Global preprocessing already reached a fixed point. Restricting the
        // residual to one connected component changes no neighborhood, so a
        // second preprocessing pass could not fire another rule.
        //
        // The subgraph is eliminated on and comes back spent, so the run works
        // on the copy kept for it, refreshed from the subgraph first.
        let sub_graph = match &mut comp_scratch.component_work {
            Some(work) => {
                work.clone_from(pristine);
                work
            }
            slot => slot.insert(pristine.clone()),
        };

        // An order that reads no salt has none to re-index.
        comp_scratch.sub_salt.clear();
        if !salt.is_empty() {
            comp_scratch
                .sub_salt
                .extend(comp.iter().map(|&v| salt[v as usize]));
        }
        // This component is re-indexed from 0, so a sampling core's weight or
        // weighted min-fill's vertex weights are re-indexed into reusable
        // buffers.
        let sub_order = if let Some(weights) = spec.order.tie_weights() {
            comp_scratch.sub_weight.clear();
            comp_scratch
                .sub_weight
                .extend(comp.iter().map(|&v| weights[v as usize]));
            spec.order.with_tie_weights(&comp_scratch.sub_weight)
        } else if let Some(weights) = spec.order.vertex_weights() {
            comp_scratch.sub_vertex_weight.clear();
            comp_scratch
                .sub_vertex_weight
                .extend(comp.iter().map(|&v| weights[v as usize]));
            spec.order
                .with_vertex_weights(&comp_scratch.sub_vertex_weight)
        } else {
            spec.order
        };
        let sub_initial_fill = component_fill.map(|fill| fill[comp_idx].as_slice());

        // Vary seed per component so sampling orders get independent randomness.
        let sub_spec = RunSpec {
            seed: spec.seed.wrapping_add(comp_idx as u64 + 1),
            order: sub_order,
            stop,
            ..spec
        };
        // Every vertex of a component subgraph is active, so its seeding scan
        // has nothing to skip and needs no list of its own.
        let (comp_steps, comp_exit, comp_residual) = run_elimination_raw(
            sub_graph,
            &ElimSteps::default(),
            &comp_scratch.sub_salt,
            SampleSeed {
                initial_fill: sub_initial_fill,
                ..SampleSeed::default()
            },
            sub_spec,
            sample,
        );

        match comp_exit {
            ElimExit::WidthLimitExceeded => return OrderRun::WidthAborted,
            ElimExit::DeadlineReached(cutoff) if !spec.complete_on_deadline => {
                return OrderRun::DeadlineAborted(cutoff);
            }
            ElimExit::Complete | ElimExit::DeadlineReached(_) => {
                comp_steps.append_reindexed(comp, base, &mut all_bags, global_rank);
            }
        }

        if matches!(comp_exit, ElimExit::DeadlineReached(_)) {
            append_residual_bag(
                comp_residual
                    .into_iter()
                    .map(|vertex| comp[vertex as usize]),
                base,
                &mut all_bags,
                global_rank,
            );
            // The soft cutoff is the construction budget, not the end of the
            // run: the components after this one still have the hard deadline
            // to be decomposed in, and one bag each is what they fall back to
            // when it passes. Their orders run against the hard deadline
            // alone, since the soft one has gone.
            if comp_exit == ElimExit::DeadlineReached(Cutoff::Soft) {
                soft_cutoff_passed = true;
                stop = ElimStop {
                    soft_deadline: None,
                    ..stop
                };
                continue;
            }
            // After the hard cutoff there is no time to start another order.
            for remaining in &components[(comp_idx + 1)..] {
                append_residual_bag(remaining.iter().copied(), base, &mut all_bags, global_rank);
            }
            return finish_after(prefix, all_bags, global_rank, comp_exit, true);
        }
    }

    // A run that bagged one component's residual on the way through stopped at
    // a deadline, whatever the components after it managed.
    let exit = if soft_cutoff_passed {
        ElimExit::DeadlineReached(Cutoff::Soft)
    } else {
        ElimExit::Complete
    };
    finish_after(
        prefix,
        all_bags,
        global_rank,
        exit,
        spec.complete_on_deadline,
    )
}
