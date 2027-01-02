//! Drop the fill edges a decomposition does not need.
//!
//! Completing every bag of a tree decomposition to a clique gives a chordal
//! graph containing the input: a triangulation, whose maximal cliques are the
//! bags of a decomposition of the same width. That triangulation is usually not
//! minimal — some of the edges it added can be taken out again and leave the
//! graph chordal, and the cliques that lose an edge get smaller.
//!
//! Removing one edge `uv` of a chordal graph leaves it chordal exactly when the
//! common neighbourhood of `u` and `v` is a clique, and a triangulation is
//! minimal exactly when no single added edge can be removed (Rose, Tarjan and
//! Lueker, "Algorithmic aspects of vertex elimination on graphs", SIAM Journal
//! on Computing 5(2), 1976). So dropping removable added edges until none is
//! left gives a minimal triangulation, and its clique tree is a decomposition
//! no wider than the one it started from.

mod bit_matrix;
mod rows;
pub mod vertex_rebuild;
mod witnesses;

use std::time::{Duration, Instant};

use bit_matrix::BitMatrix;
use rows::Rows;
use witnesses::{FillWitnesses, Known, NoWitnesses, RebuildWitnesses, Witnesses};

use super::TreeDecomposition;
use crate::deadline::{expired, remaining};
use crate::elimination::build_td::build_td_from_ranked_bags;
use crate::elimination::execution::DeadlinePacer;
use crate::elimination::minimal_triangulation::{Reach, cardinality_search};
use crate::{Error, Graph};

#[cfg(test)]
mod tests;

/// Maximum byte size of a single dense adjacency bit matrix.
///
/// At 4 MiB per matrix, graphs up to 5,761 vertices use dense bit matrices (at
/// most 12 MiB across the three matrices held during vertex reinsertion);
/// larger graphs switch to sorted neighbour lists so memory tracks the edges of
/// the completion.
const BITMATRIX_MAX_BYTES: usize = 4 * 1024 * 1024;

/// Whether one adjacency bit matrix for `vertices` vertices fits within
/// [`BITMATRIX_MAX_BYTES`].
fn uses_bitmatrix(vertices: usize) -> bool {
    vertices
        .checked_mul(vertices.div_ceil(64))
        .and_then(|words| words.checked_mul(std::mem::size_of::<u64>()))
        .is_some_and(|bytes| bytes <= BITMATRIX_MAX_BYTES)
}

/// Read-only view of one vertex's adjacency row, used by [`RebuildWitnesses`].
trait RowView: Copy {
    fn has(self, vertex: usize) -> bool;
}

impl RowView for &[u64] {
    #[inline]
    fn has(self, vertex: usize) -> bool {
        self[vertex / 64] & (1u64 << (vertex % 64)) != 0
    }
}

impl RowView for &[u32] {
    #[inline]
    fn has(self, vertex: usize) -> bool {
        self.binary_search(&(vertex as u32)).is_ok()
    }
}

/// Action returned to [`Adjacency::sweep_row`] after inspecting a candidate
/// fill edge.
enum EdgeAction {
    Keep,
    Remove,
    Stop,
}

/// Undirected loopless adjacency storage for the minimalization passes.
///
/// Both [`BitMatrix`] and [`Rows`] charge the meter identically (one word per
/// 64 vertices per row read), visit candidate fill edges in ascending order,
/// and return the same first non-adjacent pair on failed clique tests, so their
/// outputs and meter charges match bit for bit.
trait Adjacency: Default + Sized {
    type BagScratch: Default;
    type Common: Default;
    type DecomposeScratch: Default;
    type Row<'a>: RowView
    where
        Self: 'a;

    fn new(vertices: usize) -> Self;
    fn of(graph: &Graph) -> Self;
    fn num_vertices(&self) -> usize;
    fn row_view(&self, vertex: usize) -> Self::Row<'_>;
    fn edges(&self) -> u64;
    fn insert_bags(&mut self, decomposition: &TreeDecomposition, scratch: &mut Self::BagScratch);
    fn write_without_vertex(&self, vertex: usize, into: &mut Self);
    fn populate_fill_witnesses(&self, original: &Self, witnesses: &mut FillWitnesses);
    fn prepare_common(&self, common: &mut Self::Common);

    /// Visit candidate fill edges `(vertex, other)` with `other > vertex` in
    /// ascending order, skipping edges in `original` and pairs untouched for
    /// two passes (`touched[vertex] + 2 <= pass && touched[other] + 2 <= pass`).
    /// Returns `true` if `visit` requested [`EdgeAction::Stop`].
    fn sweep_row<F>(
        &mut self,
        vertex: usize,
        original: &Self,
        dropped: Option<usize>,
        touched: &mut [u32],
        pass: u32,
        visit: F,
    ) -> bool
    where
        F: FnMut(&Self, usize, &[u32]) -> EdgeAction;

    /// Whether the common neighbourhood of `left` and `right` is a clique:
    /// the size of that neighbourhood, and the lowest non-adjacent pair when it
    /// is not a clique.
    ///
    /// `hint` is a non-adjacent pair from an earlier test of the same edge:
    /// when both are still in the neighbourhood and still not adjacent the
    /// answer is known without scanning the rest. The test charges the same
    /// either way.
    fn common_neighbourhood_is_clique(
        &self,
        left: usize,
        right: usize,
        common: &mut Self::Common,
        hint: Option<(usize, usize)>,
    ) -> (u64, Option<(usize, usize)>);

    fn decompose_completion(
        &self,
        vertices: usize,
        scratch: &mut Scratch<Self>,
        deadline: Option<Instant>,
    ) -> Option<TreeDecomposition>;
}

/// Drop removable fill edges of `completion` until no pass removes any edge or
/// `deadline` expires. Returns the number of edges removed.
fn minimalize_sweep<A: Adjacency, W: Witnesses>(
    completion: &mut A,
    edge_count: usize,
    original: &A,
    dropped: Option<usize>,
    witnesses: &mut W,
    scratch: &mut Scratch<A>,
    deadline: Option<Instant>,
) -> usize {
    let vertices = completion.num_vertices();
    let words = vertices.div_ceil(64);
    crate::meter::charge(edge_count as u64);
    completion.prepare_common(&mut scratch.common);
    let common = &mut scratch.common;
    let touched = &mut scratch.touched;
    touched.clear();
    touched.resize(vertices, 0);
    let mut removed = 0;
    let mut pacer = DeadlinePacer::new();
    let mut pass = 0u32;
    loop {
        pass += 1;
        let mut removed_this_pass = 0;
        for vertex in 0..vertices {
            crate::meter::charge(words as u64);
            if pacer.due() && expired(deadline) {
                return removed + removed_this_pass;
            }
            witnesses.start_row(vertex);
            let stopped = completion.sweep_row(
                vertex,
                original,
                dropped,
                touched,
                pass,
                |completion, other, touched| {
                    if pacer.due() && expired(deadline) {
                        return EdgeAction::Stop;
                    }
                    let untouched = touched[vertex] == 0 && touched[other] == 0;
                    let hint = match witnesses.lookup(vertex, other, untouched) {
                        Known::Fails(size) => {
                            // What the test would have charged for its rows.
                            crate::meter::charge(size.saturating_mul(words as u64));
                            return EdgeAction::Keep;
                        }
                        Known::Hint(pair) => Some(pair),
                        Known::Nothing => None,
                    };
                    match completion.common_neighbourhood_is_clique(vertex, other, common, hint) {
                        (_, None) => {
                            removed_this_pass += 1;
                            EdgeAction::Remove
                        }
                        (size, Some((a, b))) => {
                            if untouched && touched[a] == 0 && touched[b] == 0 {
                                witnesses.record(size, (a, b));
                            }
                            EdgeAction::Keep
                        }
                    }
                },
            );
            if stopped {
                return removed + removed_this_pass;
            }
        }
        removed += removed_this_pass;
        if removed_this_pass == 0 {
            return removed;
        }
    }
}

/// Where a minimalization keeps its completion and the buffers the pass works
/// in. The vertex reinsertion pass hands the same workspace to every rebuild,
/// so a rebuild reuses the allocations the one before it left.
struct Workspace<A: Adjacency> {
    /// The completion the sweeps take edges out of.
    completion: A,
    scratch: Scratch<A>,
}

impl<A: Adjacency> Default for Workspace<A> {
    fn default() -> Self {
        Self {
            completion: A::default(),
            scratch: Scratch::default(),
        }
    }
}

/// The buffers of a minimalization other than the completion itself, kept
/// apart from it so that a sweep can borrow both at once.
struct Scratch<A: Adjacency> {
    /// The common neighbourhood a clique test fills in.
    common: A::Common,
    /// The sweep in which a removal last took an edge off each vertex, 0 for a
    /// vertex no removal has touched.
    touched: Vec<u32>,
    /// Storage for extracting adjacency lists before rebuilding bags, when the
    /// completion is not already held as neighbour lists.
    decompose: A::DecomposeScratch,
    /// Each vertex's position in the search's numbering.
    rank: Vec<u32>,
}

impl<A: Adjacency> Default for Scratch<A> {
    fn default() -> Self {
        Self {
            common: A::Common::default(),
            touched: Vec::new(),
            decompose: A::DecomposeScratch::default(),
            rank: Vec::new(),
        }
    }
}

/// The chordal completion of `decomposition`: every bag made a clique.
///
/// Returns `None` when `deadline` passes before every bag is in. A half-built
/// completion is not a triangulation of anything, so there is nothing to hand
/// back and the caller keeps the decomposition it had.
fn completion<A: Adjacency>(
    decomposition: &TreeDecomposition,
    vertices: usize,
    deadline: Option<Instant>,
) -> Option<A> {
    charge_completion(decomposition, deadline)?;
    let mut completion = A::new(vertices);
    completion.insert_bags(decomposition, &mut A::BagScratch::default());
    Some(completion)
}

/// The decomposition whose bags are the cliques a perfect elimination ordering
/// of `adjacency` produces.
fn decompose_adjacency(
    adjacency: &[Vec<u32>],
    rank: &mut Vec<u32>,
    pacer: &mut DeadlinePacer,
    deadline: Option<Instant>,
) -> Option<TreeDecomposition> {
    let vertices = adjacency.len();
    let selected = cardinality_search(adjacency, Reach::Neighbours, deadline)?;
    rank.clear();
    rank.resize(vertices, 0);
    for (step, &vertex) in selected.iter().rev().enumerate() {
        rank[vertex as usize] = step as u32;
    }
    let rank: &[u32] = &rank[..];
    let mut bags: Vec<Vec<u32>> = Vec::with_capacity(vertices);
    for &vertex in selected.iter().rev() {
        let row = &adjacency[vertex as usize];
        crate::meter::charge(row.len() as u64);
        if pacer.due() && expired(deadline) {
            return None;
        }
        let step = rank[vertex as usize];
        let later = |&neighbour: &u32| rank[neighbour as usize] > step;
        // The bag is the vertex and its later neighbours, and a row is
        // ascending, so writing the neighbours below the vertex, then the
        // vertex, then the rest puts the bag in order as it is built. Its
        // length is counted first, so the bag is allocated once at the size
        // it reaches.
        let split = row.partition_point(|&neighbour| neighbour < vertex);
        let mut bag = Vec::with_capacity(1 + row.iter().filter(|&n| later(n)).count());
        bag.extend(row[..split].iter().copied().filter(later));
        bag.push(vertex);
        bag.extend(row[split..].iter().copied().filter(later));
        bags.push(bag);
    }
    Some(build_td_from_ranked_bags(bags, rank))
}

/// Rebuild `decomposition` on a minimal triangulation of `graph`.
///
/// Every bag of `decomposition` is completed to a clique, the added edges that
/// can go without breaking chordality are dropped until none is left, and the
/// cliques of what remains become the new bags. The result is never wider than
/// `decomposition`, and never worse on `(width, total bag size)`: where the
/// rebuilt decomposition does not improve on that pair, the input comes back
/// unchanged.
///
/// `budget` bounds the pass, and is what a caller with a deadline of its own
/// should hand over rather than a size limit. The pass costs about what
/// completing the bags costs, which the decomposition says in advance, so a
/// budget that cannot cover that much declines the pass and returns
/// `decomposition` untouched. Past that point every loop reads the clock on a
/// stride: the completion and the rebuild return `decomposition` unchanged when
/// they run out of time, and the edge-dropping sweeps in between keep the edges
/// they had already dropped. So a run out of budget returns a decomposition
/// either way, and never later than the budget.
///
/// Up to 5,761 vertices (where one bit matrix fits within 4 MiB), the pass
/// holds the graph and completion as dense bit matrices; larger graphs switch
/// to one sorted neighbour list per vertex, so memory follows the edges the
/// bags complete to. Above 92,672 vertices it declines and returns
/// `decomposition` untouched.
///
/// # Errors
///
/// Returns an error if `decomposition` is not a valid decomposition of `graph`,
/// or if the budget is too large to represent as a deadline.
pub fn minimalize_triangulation(
    decomposition: TreeDecomposition,
    graph: &Graph,
    budget: Option<Duration>,
) -> Result<TreeDecomposition, Error> {
    decomposition.validate(graph)?;
    let deadline = budget
        .map(|budget| crate::deadline::checked(crate::meter::now(), budget, "minimalization"))
        .transpose()?;
    Ok(minimalize_at(decomposition, graph, deadline))
}

/// Saturating sum of squared bag sizes across `decomposition`.
pub(super) fn bag_squares(decomposition: &TreeDecomposition) -> u64 {
    decomposition.bags().iter().fold(0u64, |sum, bag| {
        let size = bag.vertices().len() as u64;
        sum.saturating_add(size.saturating_mul(size))
    })
}

/// What the pass costs before it can drop anything, in the units the loops
/// charge: completing the bags is one insert per pair of a bag, and the rebuild
/// after it scans every vertex once per step of its search and walks every edge
/// of the completion once. A completion has at most as many edges as there are
/// pairs in the bags, so twice the bag squares covers both.
fn projected_units(decomposition: &TreeDecomposition, vertices: usize) -> u64 {
    let squares = bag_squares(decomposition);
    let vertices = vertices as u64;
    squares
        .saturating_mul(2)
        .saturating_add(vertices.saturating_mul(vertices))
}

/// Whether there is time to run the pass over `decomposition` before `deadline`.
///
/// The size of a graph does not say what the pass costs; the size of the bags
/// behind it does, and by the time a caller asks, it has them. So the rule is
/// the projection against the clock, the way the trailing FlowCutter candidate
/// asks whether its first restart fits before it starts one. A caller that
/// gates on size first still wants this: the gate keeps the memory bounded, and
/// this keeps a graph from spending a window it does not have.
pub(crate) fn minimalize_fits(
    decomposition: &TreeDecomposition,
    graph: &Graph,
    deadline: Option<Instant>,
) -> bool {
    let vertices = graph.num_vertices() as usize;
    if !completion_fits(vertices) {
        return false;
    }
    let Some(deadline) = deadline else {
        return true;
    };
    let projected = projected_units(decomposition, vertices);
    Duration::from_millis(crate::meter::milliseconds_for_units(projected)) < remaining(deadline)
}

/// [`minimalize_triangulation`] against an absolute deadline, for a caller that
/// already holds one. The decomposition comes back unchanged when the pass
/// does not fit in what is left of the deadline, so a caller does not check
/// [`minimalize_fits`] itself.
pub(crate) fn minimalize_at(
    decomposition: TreeDecomposition,
    graph: &Graph,
    deadline: Option<Instant>,
) -> TreeDecomposition {
    match minimalization_candidate(&decomposition, graph, deadline) {
        Some(rebuilt) if rebuilt.quality_key() < decomposition.quality_key() => rebuilt,
        _ => decomposition,
    }
}

/// Build the refined triangulation, leaving the caller's selection policy out.
fn minimalization_candidate(
    decomposition: &TreeDecomposition,
    graph: &Graph,
    deadline: Option<Instant>,
) -> Option<TreeDecomposition> {
    if uses_bitmatrix(graph.num_vertices() as usize) {
        minimalization_candidate_with::<BitMatrix>(decomposition, graph, deadline)
    } else {
        minimalization_candidate_with::<Rows>(decomposition, graph, deadline)
    }
}

fn minimalization_candidate_with<A: Adjacency>(
    decomposition: &TreeDecomposition,
    graph: &Graph,
    deadline: Option<Instant>,
) -> Option<TreeDecomposition> {
    let vertices = graph.num_vertices() as usize;
    if vertices == 0 || !minimalize_fits(decomposition, graph, deadline) {
        return None;
    }
    let mut work = Workspace {
        completion: completion::<A>(decomposition, vertices, deadline)?,
        scratch: Scratch::default(),
    };
    let original = A::of(graph);
    refine_completion(
        &mut work,
        vertices,
        graph.edges().len(),
        &original,
        None,
        &mut NoWitnesses,
        deadline,
    )
}

/// The most vertices the passes here take on.
///
/// Rebuilding the bags scans every vertex once per step of its search, `n²`
/// work whatever the edges, which a caller that gave no deadline to decline
/// against would otherwise start unconditionally. The figure is where a bit
/// per ordered pair of vertices, which the passes held when it was set,
/// reaches a gibibyte. It is past everything the crate's own paths reach — the
/// portfolio's closing stages gate at 2,000 vertices and the prime-separator
/// search at about 23,000 — so the cap answers only a caller that comes to the
/// public entry points with a graph this size.
const MAX_VERTICES: usize = 92_672;

/// Whether a graph of `vertices` vertices is within [`MAX_VERTICES`].
pub(crate) fn completion_fits(vertices: usize) -> bool {
    vertices <= MAX_VERTICES
}

struct SharedState<A: Adjacency> {
    original: A,
    completion: A,
    witnesses: FillWitnesses,
    /// Scratch reused by `insert_bags` across rounds.
    bags: A::BagScratch,
    /// Where each rebuild minimalizes, kept from one rebuild to the next.
    work: Workspace<A>,
}

impl<A: Adjacency> SharedState<A> {
    fn new(graph: &Graph) -> Self {
        let vertices = graph.num_vertices() as usize;
        Self {
            original: A::of(graph),
            completion: A::new(vertices),
            witnesses: FillWitnesses::default(),
            bags: A::BagScratch::default(),
            work: Workspace::default(),
        }
    }

    fn complete(&mut self, decomposition: &TreeDecomposition) {
        self.completion.insert_bags(decomposition, &mut self.bags);
        self.completion
            .populate_fill_witnesses(&self.original, &mut self.witnesses);
    }

    fn rebuild_candidate(
        &mut self,
        decomposition: &TreeDecomposition,
        vertex: u32,
        edge_count: usize,
        deadline: Option<Instant>,
    ) -> Option<TreeDecomposition> {
        let vertices = decomposition.num_vertices() as usize;
        if vertices == 0 {
            return None;
        }
        charge_completion(decomposition, deadline)?;
        // The fields are taken apart so that the rebuild can read the round's
        // completion while it writes its own into the workspace beside it.
        let Self {
            original,
            completion,
            witnesses,
            work,
            // The bag scratch belongs to `complete`, which has already run.
            bags: _,
        } = self;
        completion.write_without_vertex(vertex as usize, &mut work.completion);
        let mut witnesses = RebuildWitnesses::new(
            witnesses,
            completion.row_view(vertex as usize),
            vertex as usize,
        );
        refine_completion(
            work,
            vertices,
            edge_count,
            original,
            Some(vertex as usize),
            &mut witnesses,
            deadline,
        )
    }
}

enum SharedCompletionInner {
    Dense(SharedState<BitMatrix>),
    Sparse(SharedState<Rows>),
}

/// What the vertex reinsertion pass shares across its rebuilds: the edges of
/// the graph, and the completion of the tree the rebuilds start from, both
/// in the graph's own ids. Each rebuild derives its completion from the
/// second by dropping one vertex instead of completing its bags again.
pub(super) struct SharedCompletion(SharedCompletionInner);

impl SharedCompletion {
    pub(super) fn new(graph: &Graph) -> Self {
        if uses_bitmatrix(graph.num_vertices() as usize) {
            Self(SharedCompletionInner::Dense(SharedState::new(graph)))
        } else {
            Self(SharedCompletionInner::Sparse(SharedState::new(graph)))
        }
    }

    /// Complete the bags of `decomposition`, the tree the next rebuilds start
    /// from, in place of whatever was completed before.
    pub(super) fn complete(&mut self, decomposition: &TreeDecomposition) {
        match &mut self.0 {
            SharedCompletionInner::Dense(state) => state.complete(decomposition),
            SharedCompletionInner::Sparse(state) => state.complete(decomposition),
        }
    }
}

/// [`minimalization_candidate`] for `decomposition`, the tree the shared
/// completion was built from projected off `vertex` and compacted, over the
/// graph less `vertex` with `edge_count` edges. The work is charged as the
/// general pass charges it, so the two agree on every deadline they read.
pub(super) fn rebuild_candidate(
    decomposition: &TreeDecomposition,
    shared: &mut SharedCompletion,
    vertex: u32,
    edge_count: usize,
    deadline: Option<Instant>,
) -> Option<TreeDecomposition> {
    // No fit gate here: the sweep and the rebuild stop at the deadline on
    // their own, the reinsertion pass runs to that deadline in any case, and
    // the projection a gate would use overstates what the shared completion
    // costs by an order of magnitude.
    match &mut shared.0 {
        SharedCompletionInner::Dense(state) => {
            state.rebuild_candidate(decomposition, vertex, edge_count, deadline)
        }
        SharedCompletionInner::Sparse(state) => {
            state.rebuild_candidate(decomposition, vertex, edge_count, deadline)
        }
    }
}

/// Charge what completing the bags of `decomposition` costs and read the
/// deadline on the pacer's stride. `None` where the deadline passed partway.
///
/// A bag is charged before it would go in, since one wide bag is millions of
/// inserts and the pacer has to see it coming rather than afterwards.
/// [`rebuild_candidate`] derives its completion from the shared one instead of
/// building it, and charges here so that the two passes agree on every
/// deadline they read.
fn charge_completion(decomposition: &TreeDecomposition, deadline: Option<Instant>) -> Option<()> {
    let mut pacer = DeadlinePacer::new();
    for bag in decomposition.bags() {
        let bag = bag.vertices();
        crate::meter::charge((bag.len().saturating_mul(bag.len())) as u64);
        if pacer.due() && expired(deadline) {
            return None;
        }
    }
    Some(())
}

/// Subtract `reserve` from an optional cutoff. Returns `None` when subtracting
/// `reserve` underflows the `Instant` epoch (meaning the reserved cutoff has
/// already passed), `Some(None)` when no cutoff was set, and `Some(Some(earlier))`
/// otherwise.
fn reserve_cutoff(cutoff: Option<Instant>, reserve: Duration) -> Option<Option<Instant>> {
    match cutoff {
        None => Some(None),
        Some(end) => end.checked_sub(reserve).map(Some),
    }
}

/// Drop the removable fill edges of `completion` and rebuild the bags.
fn refine_completion<A: Adjacency>(
    work: &mut Workspace<A>,
    vertices: usize,
    edge_count: usize,
    original: &A,
    dropped: Option<usize>,
    witnesses: &mut impl Witnesses,
    deadline: Option<Instant>,
) -> Option<TreeDecomposition> {
    let Workspace {
        completion,
        scratch,
    } = work;
    // The sweeps stop early enough to leave the rebuild its own time. Without
    // that they would run to the deadline itself and the rebuild would put the
    // whole pass past it, which is the one outcome a caller cannot use: it has
    // a decomposition either way, and only the clock decides whether anyone is
    // still waiting for it.
    // A millisecond on top of the estimate, because the estimate rounds down to
    // whole milliseconds and a small graph would otherwise reserve nothing.
    let rebuild = Duration::from_millis(
        crate::meter::milliseconds_for_units(rebuild_units(vertices as u64, completion.edges()))
            .saturating_add(1),
    );
    let sweep_deadline = reserve_cutoff(deadline, rebuild)?;
    // Public `vertex_rebuild::Session::advance` carries its real-time deadline
    // only through `WallGuard` (with `deadline == None`), even when the work
    // meter is armed. Tightening `WallGuard` for the sweep reserves rebuild
    // time on the wall clock without mixing clocks. When a metered run supplies
    // its own explicit `deadline`, an enclosing `WallGuard` stays untouched so
    // the run remains repeatable up to the wall cutoff.
    let wall = (deadline.is_none() || !crate::meter::is_armed())
        .then(crate::deadline::wall_cutoff)
        .flatten();
    let sweep_wall = reserve_cutoff(wall, rebuild)?;
    let removed = {
        let _sweep_wall = crate::deadline::WallGuard::new(sweep_wall);
        minimalize_sweep(
            completion,
            edge_count,
            original,
            dropped,
            witnesses,
            scratch,
            sweep_deadline,
        )
    };
    if removed == 0 {
        return None;
    }
    completion.decompose_completion(vertices, scratch, deadline)
}

/// What rebuilding the bags from a completion of `vertices` vertices and
/// `edges` edges costs, in the units the loops charge: the search scans every
/// vertex once per step and walks the edges, counted at four units an edge.
fn rebuild_units(vertices: u64, edges: u64) -> u64 {
    vertices
        .saturating_mul(vertices)
        .saturating_add(edges.saturating_mul(4))
}
