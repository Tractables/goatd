//! Decompose the projection onto one side of a bipartite graph, then put the
//! other side back.
//!
//! On a bipartite graph one side `S` is an independent set, so eliminating any
//! subset `D` of `S` first adds no edge inside `D` and each of its vertices
//! leaves a bag of its own neighbourhood plus itself. What is left is the
//! projection: everything outside `D`, with every neighbourhood of a `D`
//! vertex turned into a clique. Decomposing the projection and putting `D`
//! back therefore gives a decomposition of the whole graph of width
//!
//! ```text
//! max(width of the projection, largest degree over D)
//! ```
//!
//! Hides 2-colouring, side pricing, projection construction, and bag lifting
//! behind [`is_bipartite`] and [`run`].

use std::time::Duration;

use crate::deadline::expired;
use crate::{Error, Graph, TreeDecomposition};

use super::candidates::CandidateSet;
use super::config::{MIN_FLOWCUTTER_CANDIDATE_MS, PortfolioConfig};
use super::residual::rooted_bag_depths;
use super::trace::{CandidateOrigin, CandidateOutcome, CandidateTrace, Pass, Stage};
use super::{Collection, InitialOrderBuilder, TraceSink, run_portfolio};

/// The share of the portfolio's whole window the bipartite lift may spend,
/// split between the sides it tries.
///
/// A quarter rather than half: the projection is the smaller graph of the two,
/// so it reaches its width in less time than the input does, and what the lift
/// spends is time the orders on the input do not get. The orders have to keep
/// most of the window, because on a graph where the projection is no better
/// than the input they are what produces the answer.
const BIPARTITE_LIFT_SHARE: f64 = 0.25;

/// The quantiles of a side's degrees the cutoffs are taken from, after the
/// whole side.
///
/// They stop at the top tenth. A cutoff further down keeps most of the side,
/// which is the input graph again, and the rest of the schedule already
/// searches that with the whole window instead of a rung's slice of a share.
const CUTOFF_QUANTILES: [f64; 2] = [0.99, 0.90];

/// The input's adjacency lists, which both the colouring and the projection
/// read several times.
fn adjacency(graph: &Graph) -> Vec<Vec<u32>> {
    crate::meter::charge(graph.edges().len() as u64);
    crate::adjacency::lists(graph)
}

/// The two sides of a 2-colouring, or `None` when the graph has an odd cycle.
/// Each component is coloured on its own, which is all the lift needs: either
/// side is an independent set whatever the components did.
fn sides(adjacency: &[Vec<u32>]) -> Option<[Vec<u32>; 2]> {
    crate::meter::charge(adjacency.len() as u64);
    let mut colour = vec![u8::MAX; adjacency.len()];
    let mut queue = Vec::new();
    let mut out = [Vec::new(), Vec::new()];
    for start in 0..adjacency.len() {
        if colour[start] != u8::MAX {
            continue;
        }
        colour[start] = 0;
        out[0].push(start as u32);
        queue.push(start as u32);
        while let Some(vertex) = queue.pop() {
            let next = 1 - colour[vertex as usize];
            for &neighbour in &adjacency[vertex as usize] {
                if colour[neighbour as usize] == u8::MAX {
                    colour[neighbour as usize] = next;
                    out[next as usize].push(neighbour);
                    queue.push(neighbour);
                } else if colour[neighbour as usize] == colour[vertex as usize] {
                    return None;
                }
            }
        }
    }
    Some(out)
}

/// Whether `graph` is 2-colourable (has no odd cycle).
///
/// Walks the graph once on flat compressed adjacency, without building the two
/// side lists that [`sides`] returns for a projection.
pub(super) fn is_bipartite(graph: &Graph) -> bool {
    if graph.edges().is_empty() {
        return true;
    }
    crate::meter::charge((graph.num_vertices() as u64).saturating_add(graph.edges().len() as u64));
    let adjacency = crate::adjacency::Adjacency::of(graph);
    let num_vertices = adjacency.vertex_count();
    let mut colour = vec![u8::MAX; num_vertices];
    let mut stack = Vec::new();
    for start in 0..num_vertices {
        if colour[start] != u8::MAX || adjacency.neighbours(start).is_empty() {
            continue;
        }
        colour[start] = 0;
        stack.push(start as u32);
        while let Some(vertex) = stack.pop() {
            let next = 1 - colour[vertex as usize];
            for &neighbour in adjacency.neighbours(vertex as usize) {
                let neighbour_colour = colour[neighbour as usize];
                if neighbour_colour == u8::MAX {
                    colour[neighbour as usize] = next;
                    stack.push(neighbour);
                } else if neighbour_colour == colour[vertex as usize] {
                    return false;
                }
            }
        }
    }
    true
}

/// The graph left when part of one side is eliminated, and what it takes to
/// put those vertices back.
struct Projection {
    /// Projection vertex `i` is input vertex `vertices[i]`.
    vertices: Vec<u32>,
    /// The projection itself: everything that was not eliminated, with each
    /// eliminated vertex's neighbourhood a clique.
    graph: Graph,
    /// One entry per eliminated vertex: its input id and its neighbourhood in
    /// projection ids.
    eliminated: Vec<(u32, Vec<u32>)>,
    /// The largest neighbourhood over the eliminated side, which is the width
    /// those vertices contribute.
    eliminated_width: u32,
}

/// What one rung of the ladder costs: eliminating the vertices of a side whose
/// degree is at most `cutoff`, and keeping the rest.
#[derive(Clone, Copy, Debug)]
struct Price {
    /// Vertices of the side with a degree above this are kept rather than
    /// eliminated. [`u32::MAX`] eliminates the whole side.
    cutoff: u32,
    /// The clique edges the eliminations add, counted with their repeats.
    pairs: usize,
    /// The input edges the kept vertices of the side bring with them.
    kept_edges: usize,
    /// How many vertices of the side the cutoff keeps.
    kept: usize,
}

impl Price {
    /// Edges of work: what building this projection costs, and what stands for
    /// the size of the search over it.
    fn work(self) -> usize {
        self.pairs.saturating_add(self.kept_edges)
    }
}

/// What eliminating the short vertices of `side` would cost, or `None` when
/// the clique edges are over `limit`.
fn price(adjacency: &[Vec<u32>], side: &[u32], cutoff: u32, limit: usize) -> Option<Price> {
    let mut priced = Price {
        cutoff,
        pairs: 0,
        kept_edges: 0,
        kept: 0,
    };
    for &vertex in side {
        let degree = adjacency[vertex as usize].len();
        if degree as u64 > u64::from(cutoff) {
            priced.kept += 1;
            priced.kept_edges = priced.kept_edges.saturating_add(degree);
            continue;
        }
        priced.pairs = priced
            .pairs
            .saturating_add(degree.saturating_mul(degree.saturating_sub(1)) / 2);
        if priced.pairs > limit {
            return None;
        }
    }
    Some(priced)
}

/// The cutoffs to walk on `side`, largest first.
fn cutoffs(adjacency: &[Vec<u32>], side: &[u32]) -> Vec<u32> {
    crate::meter::charge(side.len() as u64);
    let mut degrees: Vec<u32> = side
        .iter()
        .map(|&vertex| adjacency[vertex as usize].len() as u32)
        .collect();
    degrees.sort_unstable();
    // Only the one rung for an empty side: the callers filter those out, but
    // this is the shared entry point and the quantile arithmetic below needs a
    // vertex to index.
    let Some(&widest) = degrees.last() else {
        return vec![u32::MAX];
    };
    let mut out = vec![u32::MAX];
    for quantile in CUTOFF_QUANTILES {
        let index = (quantile * (degrees.len() - 1) as f64) as usize;
        let cutoff = degrees[index];
        // A rung that eliminates nothing leaves the input graph, one that
        // eliminates everything repeats the whole side, and one that repeats
        // the rung above it is the same search twice.
        if cutoff > 0 && cutoff < widest && !out.contains(&cutoff) {
            out.push(cutoff);
        }
    }
    out
}

/// Project `graph`, keeping `keep` and the vertices of `drop` that `priced`
/// keeps, or `None` when the projection holds more edges than the input.
fn project(
    graph: &Graph,
    adjacency: &[Vec<u32>],
    keep: &[u32],
    drop: &[u32],
    priced: Price,
) -> Option<Projection> {
    crate::meter::charge(priced.work() as u64);

    let mut local = vec![u32::MAX; graph.num_vertices() as usize];
    let mut vertices = Vec::with_capacity(keep.len() + priced.kept);
    for &vertex in keep.iter().chain(
        drop.iter()
            .filter(|&&vertex| adjacency[vertex as usize].len() as u64 > u64::from(priced.cutoff)),
    ) {
        local[vertex as usize] = vertices.len() as u32;
        vertices.push(vertex);
    }
    let mut edges = Vec::with_capacity(priced.work());
    let mut eliminated = Vec::with_capacity(drop.len().saturating_sub(priced.kept));
    let mut eliminated_width = 0u32;
    for &vertex in drop {
        if local[vertex as usize] != u32::MAX {
            // A vertex the cutoff kept: its own edges stay as they are.
            let here = local[vertex as usize];
            edges.extend(
                adjacency[vertex as usize]
                    .iter()
                    .map(|&neighbour| (here, local[neighbour as usize])),
            );
            continue;
        }
        let neighbourhood: Vec<u32> = adjacency[vertex as usize]
            .iter()
            .map(|&neighbour| local[neighbour as usize])
            .collect();
        debug_assert!(neighbourhood.iter().all(|&n| n != u32::MAX));
        eliminated_width = eliminated_width.max(neighbourhood.len() as u32);
        for (offset, &left) in neighbourhood.iter().enumerate() {
            for &right in &neighbourhood[offset + 1..] {
                edges.push((left, right));
            }
        }
        eliminated.push((vertex, neighbourhood));
    }
    // A colouring that put an endpoint outside the projection would be the
    // bug the assertion above names; the rung is skipped rather than taking
    // the process down with it.
    let projected = Graph::try_new(vertices.len() as u32, edges).ok()?;
    if projected.edges().len() > graph.edges().len() {
        return None;
    }
    Some(Projection {
        graph: projected,
        vertices,
        eliminated,
        eliminated_width,
    })
}

impl Projection {
    /// Weights for the projection's vertices, taken from the input's.
    fn weights(&self, weights: &[u32]) -> Vec<u32> {
        self.vertices
            .iter()
            .map(|&vertex| weights[vertex as usize])
            .collect()
    }

    /// The width the lift of `projection` would have, without building it.
    fn lifted_width(&self, projection: &TreeDecomposition) -> u32 {
        projection.treewidth().max(self.eliminated_width)
    }

    /// Put the eliminated side back into a decomposition of the projection.
    ///
    /// # Errors
    ///
    /// Returns an error when no bag holds an eliminated vertex's neighbourhood,
    /// which cannot happen for a valid decomposition of this projection.
    fn lift(
        &self,
        graph: &Graph,
        projection: &TreeDecomposition,
    ) -> Result<TreeDecomposition, Error> {
        crate::meter::charge(projection.total_bag_size() as u64);
        let mut bags: Vec<Vec<u32>> = projection
            .bags()
            .iter()
            .map(|bag| {
                bag.vertices()
                    .iter()
                    .map(|&vertex| self.vertices[vertex as usize])
                    .collect()
            })
            .collect();
        let mut edges: Vec<(usize, usize)> = projection.tree_edges().collect();

        let (depth, shallowest) =
            rooted_bag_depths(projection, self.vertices.len(), 0, |v| v as usize);
        // One stamp per projection vertex, so the containment check below
        // costs the size of the neighbourhood rather than the size of the bag.
        let mut stamp = vec![u32::MAX; self.vertices.len()];
        for (index, &(vertex, ref neighbourhood)) in self.eliminated.iter().enumerate() {
            let index = index as u32;
            if neighbourhood.is_empty() {
                bags.push(vec![vertex]);
                continue;
            }
            let host = neighbourhood
                .iter()
                .map(|&neighbour| shallowest[neighbour as usize])
                .max_by_key(|&bag| depth[bag])
                .expect("a non-empty neighbourhood has a deepest bag");
            for &member in projection.bags()[host].vertices() {
                stamp[member as usize] = index;
            }
            if let Some(&missing) = neighbourhood
                .iter()
                .find(|&&member| stamp[member as usize] != index)
            {
                return Err(Error::InvalidInput(format!(
                    "the bipartite lift found no bag holding the neighbourhood of vertex \
                     {vertex}: bag {host} is missing {}",
                    self.vertices[missing as usize]
                )));
            }
            let mut bag = Vec::with_capacity(neighbourhood.len() + 1);
            bag.push(vertex);
            bag.extend(
                neighbourhood
                    .iter()
                    .map(|&neighbour| self.vertices[neighbour as usize]),
            );
            bag.sort_unstable();
            bags.push(bag);
            edges.push((bags.len() - 1, host));
        }
        TreeDecomposition::new_trusted(graph, bags, edges)
    }
}

struct LiftContext<'a> {
    graph: &'a Graph,
    weights: &'a [u32],
    seed: u64,
    initial_orders: InitialOrderBuilder,
    config: PortfolioConfig,
    share: Duration,
    affordable: f64,
    limit: usize,
    origin: CandidateOrigin,
}

impl LiftContext<'_> {
    fn build_ladder(&self, adjacency: &[Vec<u32>], drop: &[u32], whole: Price) -> Vec<Price> {
        let mut ladder = Vec::new();
        let mut work = self.graph.edges().len();
        for cutoff in cutoffs(adjacency, drop) {
            let priced = if cutoff == u32::MAX {
                whole
            } else {
                let Some(priced) = price(adjacency, drop, cutoff, self.limit) else {
                    continue;
                };
                priced
            };
            let next = work.saturating_add(priced.work());
            if !ladder.is_empty() && next as f64 > self.affordable {
                break;
            }
            work = next;
            ladder.push(priced);
        }
        ladder
    }

    fn subrun_config(&self, slice: Duration) -> PortfolioConfig {
        let mut sub = self.config;
        sub.bipartite_lift = None;
        sub.soft_budget = Some(slice / 2);
        sub.hard_budget = Some(slice);
        // A slice too short for the trailing candidate drops it rather than
        // refusing the configuration: the sub-run is a search of the
        // projection, not a place to spend a FlowCutter window that small.
        sub.flowcutter_budget = self
            .config
            .flowcutter_budget
            .map(|_| slice / 2)
            .filter(|budget| *budget >= Duration::from_millis(MIN_FLOWCUTTER_CANDIDATE_MS));
        sub
    }

    /// Run one side's degree-quantile ladder, returning `Some(outcome)` if at
    /// least one rung built a projection, or `None` if every rung exceeded the
    /// input edge count.
    fn run_side(
        &self,
        adjacency: &[Vec<u32>],
        keep: &[u32],
        drop: &[u32],
        whole: Price,
        candidates: &mut CandidateSet,
    ) -> Result<Option<CandidateOutcome>, Error> {
        let mut ladder = self.build_ladder(adjacency, drop, whole);
        let mut slice = self.share / ladder.len().max(1) as u32;
        if slice < Duration::from_millis(2 * MIN_FLOWCUTTER_CANDIDATE_MS) {
            ladder.truncate(1);
            slice = self.share;
        }
        let hard_deadline = candidates.deadline();
        let mut produced_any = false;
        let mut reported = None;
        for priced in ladder {
            // Each rung is a whole sub-run, so a caller who asked to stop, or
            // a window the rungs before this one overran, waits out one more
            // elimination and its writeout unless it is read here.
            if expired(hard_deadline) {
                break;
            }
            let Some(projection) = project(self.graph, adjacency, keep, drop, priced) else {
                continue;
            };
            produced_any = true;
            let sub = self.subrun_config(slice);
            let sub_weights = projection.weights(self.weights);
            let found = run_subrun(
                &projection.graph,
                &sub_weights,
                self.seed,
                self.initial_orders,
                sub,
                &mut |_| {},
            )?;
            // What the lift would be worth is known from the projection's
            // width and the degrees of the vertices that were eliminated, so a
            // lift that cannot beat what is already there is not built.
            if let Some(found) = found
                && candidates
                    .best_width()
                    .is_none_or(|best| projection.lifted_width(&found) <= best)
            {
                let outcome = candidates.push(projection.lift(self.graph, &found)?, self.origin);
                if prefer_outcome(reported, outcome) {
                    reported = Some(outcome);
                }
            }
        }
        Ok(produced_any.then(|| reported.unwrap_or(CandidateOutcome::WidthAborted)))
    }
}

fn prefer_outcome(reported: Option<CandidateOutcome>, outcome: CandidateOutcome) -> bool {
    match (reported, outcome) {
        (None, _) => true,
        (
            Some(CandidateOutcome::Produced {
                width: prev_width,
                total_bag_size: prev_bags,
                best: prev_best,
                ..
            }),
            CandidateOutcome::Produced {
                width,
                total_bag_size,
                best,
                ..
            },
        ) => best || (!prev_best && (width, total_bag_size) < (prev_width, prev_bags)),
        _ => false,
    }
}

/// Decompose the projection onto one side of a bipartite graph and put the
/// eliminated vertices back, as one more candidate.
///
/// Runs before the elimination orders, so the width it finds bounds them.
/// Returns `Ok(Some(true))` when the input was found to be bipartite,
/// `Ok(Some(false))` when 2-colouring found an odd cycle, and `Ok(None)` when
/// the stage returned early without colouring the graph (because the lift or
/// soft budget is unset).
///
/// # Errors
///
/// Returns an error when the sub-run does, and when a lift finds no bag to put
/// an eliminated vertex in, which is a defect rather than a property of the
/// graph.
pub(super) fn run(
    graph: &Graph,
    weights: &[u32],
    seed: u64,
    initial_orders: InitialOrderBuilder,
    config: PortfolioConfig,
    candidates: &mut CandidateSet,
    trace: &mut TraceSink<'_>,
) -> Result<Option<bool>, Error> {
    let origin = CandidateOrigin {
        stage: Stage::BipartiteLift,
        seed,
        pass: Pass::Only,
    };
    let give_up = |trace: &mut TraceSink<'_>| {
        trace.report(origin, CandidateOutcome::NotStarted);
    };

    // The stage needs a budget to take a share of, and a graph to colour.
    let (Some(edge_factor), Some(soft_budget)) =
        (config.bipartite_lift.map(|f| f.0), config.soft_budget)
    else {
        return Ok(None);
    };
    if graph.num_vertices() == 0 {
        return Ok(Some(true));
    }
    let adj = adjacency(graph);
    // A graph with an odd cycle has no side to eliminate, and the stage
    // reports nothing: there was no candidate to give up on.
    let Some([first, second]) = sides(&adj) else {
        return Ok(Some(false));
    };
    // A side to keep and a side to eliminate, whichever way round they are
    // taken: an empty one leaves nothing to project either way.
    if first.is_empty() || second.is_empty() {
        give_up(trace);
        return Ok(Some(true));
    }

    let limit = (edge_factor * graph.edges().len() as f64) as usize;
    let mut priced_sides: Vec<(&Vec<u32>, &Vec<u32>, Price)> =
        [(&first, &second), (&second, &first)]
            .into_iter()
            .filter_map(|(keep, drop)| {
                price(&adj, drop, u32::MAX, limit).map(|priced| (keep, drop, priced))
            })
            .collect();
    if priced_sides.is_empty() {
        give_up(trace);
        return Ok(Some(true));
    }
    priced_sides.sort_by_key(|&(_, _, priced)| priced.work());

    let window = config
        .hard_budget
        .unwrap_or_else(|| soft_budget.saturating_mul(2));
    let share = window.mul_f64(BIPARTITE_LIFT_SHARE);
    let affordable = config.bipartite_lift_rate.0 * share.as_millis() as f64;
    let cheapest = (graph.edges().len() + priced_sides[0].2.work()) as f64;
    if cheapest > affordable {
        give_up(trace);
        return Ok(Some(true));
    }

    let ctx = LiftContext {
        graph,
        weights,
        seed,
        initial_orders,
        config,
        share,
        affordable,
        limit,
        origin,
    };
    for (keep, drop, whole) in priced_sides {
        if let Some(outcome) = ctx.run_side(&adj, keep, drop, whole, candidates)? {
            trace.report(origin, outcome);
            return Ok(Some(true));
        }
    }
    give_up(trace);
    Ok(Some(true))
}

/// Run the projected sub-portfolio for one [`run`] rung, keeping sampled
/// relative-fill disabled inside the recursive call.
fn run_subrun(
    graph: &Graph,
    weights: &[u32],
    seed: u64,
    initial_orders: InitialOrderBuilder,
    config: PortfolioConfig,
    trace: &mut dyn FnMut(CandidateTrace),
) -> Result<Option<TreeDecomposition>, Error> {
    Ok(run_portfolio(
        graph,
        weights,
        seed,
        initial_orders,
        config,
        Collection::best_only(false).without_relative_fill_sampling(),
        trace,
    )?
    .into_decompositions()
    .into_iter()
    .next())
}

#[cfg(test)]
pub(super) fn run_subrun_for_test(
    graph: &Graph,
    weights: &[u32],
    seed: u64,
    initial_orders: InitialOrderBuilder,
    config: PortfolioConfig,
    trace: &mut dyn FnMut(CandidateTrace),
) -> Result<Option<TreeDecomposition>, Error> {
    run_subrun(graph, weights, seed, initial_orders, config, trace)
}

#[cfg(test)]
pub(super) fn project_smaller_side_for_test(
    graph: &Graph,
    weights: &[u32],
) -> Option<(Graph, Vec<u32>)> {
    let adj = adjacency(graph);
    let [first, second] = sides(&adj)?;
    let (keep, drop) = if first.len() <= second.len() {
        (&first, &second)
    } else {
        (&second, &first)
    };
    let priced = price(&adj, drop, u32::MAX, usize::MAX)?;
    let projection = project(graph, &adj, keep, drop, priced)?;
    let sub_weights = projection.weights(weights);
    Some((projection.graph, sub_weights))
}

#[cfg(test)]
#[path = "tests/bipartite_lift.rs"]
mod tests;
