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

pub mod vertex_rebuild;

use std::time::{Duration, Instant};

use super::TreeDecomposition;
use crate::deadline::{expired, remaining};
use crate::elimination::build_td::build_td_from_ranked_bags;
use crate::elimination::execution::DeadlinePacer;
use crate::elimination::minimal_triangulation::{Reach, cardinality_search};
use crate::{Error, Graph};

#[cfg(test)]
mod tests;

/// A graph as one ascending neighbour list per vertex.
///
/// The passes charge reading a row as a word per 64 vertices of the graph,
/// whatever the row holds: the unit their deadlines and projections are set in.
#[derive(Default)]
struct Rows {
    rows: Vec<Vec<u32>>,
}

impl Rows {
    fn new(vertices: usize) -> Self {
        Self {
            rows: vec![Vec::new(); vertices],
        }
    }

    /// The edges of `graph`, less its loops.
    fn of(graph: &Graph) -> Self {
        let mut rows = Self::new(graph.num_vertices() as usize);
        for &(left, right) in graph.edges() {
            if left != right {
                rows.rows[left as usize].push(right);
                rows.rows[right as usize].push(left);
            }
        }
        for row in &mut rows.rows {
            row.sort_unstable();
            row.dedup();
        }
        rows
    }

    /// The words of 64 vertices a row is charged as.
    fn words(&self) -> usize {
        self.rows.len().div_ceil(64)
    }

    fn row(&self, vertex: usize) -> &[u32] {
        &self.rows[vertex]
    }

    fn contains(&self, vertex: usize, other: usize) -> bool {
        self.rows[vertex].binary_search(&(other as u32)).is_ok()
    }

    fn remove(&mut self, vertex: usize, other: usize) {
        for (row, gone) in [(vertex, other), (other, vertex)] {
            let row = &mut self.rows[row];
            if let Ok(position) = row.binary_search(&(gone as u32)) {
                row.remove(position);
            }
        }
    }

    /// How many edges the set holds.
    fn edges(&self) -> u64 {
        crate::meter::charge((self.rows.len() * self.words()) as u64);
        self.rows.iter().map(|row| row.len() as u64).sum::<u64>() / 2
    }

    /// Write into `into` this set restricted to the vertices other than
    /// `vertex`, the ids above it lowered by one, over `vertices - 1`
    /// vertices: what completing the bags of a decomposition projected off
    /// `vertex` gives, since a pair shares a bag of the projection exactly
    /// when it shared one before.
    ///
    /// Every row of `into` is written, so a caller that rebuilds one vertex
    /// after another hands the same rows back each time and their allocations
    /// are reused.
    fn write_without_vertex(&self, vertex: usize, into: &mut Rows) {
        let dropped = vertex as u32;
        into.rows
            .resize_with(self.rows.len().saturating_sub(1), Vec::new);
        let kept = self
            .rows
            .iter()
            .enumerate()
            .filter(|&(row, _)| row != vertex)
            .map(|(_, row)| row);
        for (row, target) in kept.zip(&mut into.rows) {
            let split = row.partition_point(|&other| other < dropped);
            let after = if row.get(split) == Some(&dropped) {
                &row[split + 1..]
            } else {
                &row[split..]
            };
            target.clear();
            target.reserve(split + after.len());
            target.extend_from_slice(&row[..split]);
            target.extend(after.iter().map(|&other| other - 1));
        }
    }
}

/// The first position at or after `from` whose entry in the ascending `row` is
/// not below `target`, found by doubling steps and then a binary search, so a
/// walk over a short list against a long row reads little of the row.
fn seek(row: &[u32], from: usize, target: u32) -> usize {
    let rest = &row[from..];
    let mut bound = 1;
    while bound < rest.len() && rest[bound] < target {
        bound *= 2;
    }
    let start = bound / 2;
    from + start + rest[start..bound.min(rest.len())].partition_point(|&entry| entry < target)
}

/// The members both ascending rows hold, ascending, into `into`.
fn intersect(left: &[u32], right: &[u32], into: &mut Vec<u32>) {
    into.clear();
    let (short, long) = if left.len() <= right.len() {
        (left, right)
    } else {
        (right, left)
    };
    let mut cursor = 0;
    for &member in short {
        cursor = seek(long, cursor, member);
        match long.get(cursor) {
            None => break,
            Some(&found) if found == member => into.push(member),
            Some(_) => {}
        }
    }
}

/// Whether the common neighbourhood of `left` and `right` is a clique, which is
/// what makes the edge between them removable without breaking chordality:
/// the size of that neighbourhood, and two of its members that are not
/// adjacent when it is not a clique.
///
/// `hint` is such a pair from an earlier test of the same edge: when both
/// are still in the neighbourhood and still not adjacent the answer is known
/// without walking the members. The test charges the same either way; only
/// the order it looks in changes, and every order gives the same answer.
fn common_neighbourhood_is_clique(
    graph: &Rows,
    left: usize,
    right: usize,
    common: &mut Vec<u32>,
    hint: Option<(usize, usize)>,
) -> (u64, Option<(usize, usize)>) {
    intersect(graph.row(left), graph.row(right), common);
    let common: &[u32] = common;
    let size = common.len() as u64;
    crate::meter::charge(size.saturating_mul(graph.words() as u64));
    let holds = |vertex: usize| common.binary_search(&(vertex as u32)).is_ok();
    if let Some((a, b)) = hint
        && holds(a)
        && holds(b)
        && !graph.contains(a, b)
    {
        return (size, Some((a, b)));
    }
    for (position, &member) in common.iter().enumerate() {
        let index = member as usize;
        if let Some(other) =
            first_missing_common_neighbour(&common[position + 1..], graph.row(index))
        {
            return (size, Some((index, other)));
        }
    }
    (size, None)
}

/// The first member of ascending `later` that ascending `row` lacks.
///
/// Because `common` is ascending and [`Rows`] is symmetric, by the time
/// [`common_neighbourhood_is_clique`] reaches `common[position]`, every
/// earlier member of `common` is already known to be adjacent to it; only
/// `common[position + 1..]` can hold a missing neighbour.
fn first_missing_common_neighbour(later: &[u32], row: &[u32]) -> Option<usize> {
    let mut cursor = 0;
    for &member in later {
        cursor = seek(row, cursor, member);
        if row.get(cursor) == Some(&member) {
            cursor += 1;
        } else {
            return Some(member as usize);
        }
    }
    None
}

/// What a sweep knows about an edge before testing it.
enum Known {
    Nothing,
    /// A pair that failed an earlier test of the edge, worth looking at first.
    Hint((usize, usize)),
    /// The test fails, and its common neighbourhood has this many members:
    /// nothing that could have changed the answer has changed.
    Fails(u64),
}

/// Where a sweep keeps what its failed clique tests found, so that later
/// tests of the same edge can start from it.
trait Witnesses {
    /// The sweep is about to test the edges out of `vertex`, in ascending
    /// order of the other endpoint.
    fn start_row(&mut self, vertex: usize);
    /// What is known about the edge `vertex`–`other`. `untouched` says that
    /// no removal of this sweep has touched either endpoint, so its
    /// neighbourhoods are as they were when the sweep began.
    fn lookup(&mut self, vertex: usize, other: usize, untouched: bool) -> Known;
    /// The edge last looked up failed on `pair`, with `size` common
    /// neighbours; neither endpoint nor either of the pair has been touched
    /// by a removal of this sweep.
    fn record(&mut self, size: u64, pair: (usize, usize));
}

/// The plain pass keeps nothing: it tests each edge once per sweep.
struct NoWitnesses;

impl Witnesses for NoWitnesses {
    fn start_row(&mut self, _vertex: usize) {}
    fn lookup(&mut self, _vertex: usize, _other: usize, _untouched: bool) -> Known {
        Known::Nothing
    }
    fn record(&mut self, _size: u64, _pair: (usize, usize)) {}
}

const NO_PAIR: (u32, u32) = (u32::MAX, u32::MAX);

/// One failed clique test per fill edge of a round's completion, in the
/// graph's own ids, shared by the rebuilds of the round.
///
/// Each rebuild sweeps that completion less one vertex. While a sweep has
/// removed nothing at either endpoint of a fill edge, the edge's common
/// neighbourhood is the round's less the dropped vertex, and a pair of its
/// members that the round's completion does not join is still not joined:
/// the test fails, on that pair, with one member fewer when the dropped
/// vertex was one. So one full test of the edge, in whichever rebuild comes
/// first, answers it for every later rebuild of the round that drops
/// neither vertex of the pair, and the sweep is charged as if it had read
/// the rows.
#[derive(Default)]
struct FillWitnesses {
    /// Row starts into the three lists, one per vertex and a sentinel.
    starts: Vec<usize>,
    /// The higher endpoint of each fill edge, by lower endpoint, ascending.
    others: Vec<u32>,
    /// Members of the edge's common neighbourhood in the round's completion,
    /// `u32::MAX` until a test has counted them.
    sizes: Vec<u32>,
    pairs: Vec<(u32, u32)>,
}

impl FillWitnesses {
    /// Start over for the fill edges of `completion` over `original`.
    fn rebuild(&mut self, completion: &Rows, original: &Rows) {
        self.starts.clear();
        self.others.clear();
        for (vertex, row) in completion.rows.iter().enumerate() {
            self.starts.push(self.others.len());
            let given = original.row(vertex);
            let above = row.partition_point(|&other| other as usize <= vertex);
            let mut cursor = 0;
            for &other in &row[above..] {
                cursor = seek(given, cursor, other);
                if given.get(cursor) != Some(&other) {
                    self.others.push(other);
                }
            }
        }
        self.starts.push(self.others.len());
        self.sizes.clear();
        self.sizes.resize(self.others.len(), u32::MAX);
        self.pairs.clear();
        self.pairs.resize(self.others.len(), NO_PAIR);
    }
}

/// [`FillWitnesses`] read from a sweep over `completion` less `vertex`,
/// whose ids above it sit one lower.
struct RebuildWitnesses<'a> {
    store: &'a mut FillWitnesses,
    /// The dropped vertex's row of the round's completion.
    dropped: &'a [u32],
    vertex: usize,
    /// The row being swept, in the graph's ids, and the cursor over its
    /// entries.
    left: usize,
    cursor: usize,
    end: usize,
    /// The store entry of the edge last looked up, when it has one.
    slot: Option<usize>,
}

impl RebuildWitnesses<'_> {
    fn raise(&self, v: usize) -> usize {
        v + usize::from(v >= self.vertex)
    }

    /// Whether the dropped vertex is a common neighbour of `left` and
    /// `right` in the round's completion, in the graph's ids.
    fn drops_member(&self, left: usize, right: usize) -> u64 {
        let holds = |vertex: usize| self.dropped.binary_search(&(vertex as u32)).is_ok();
        u64::from(holds(left) && holds(right))
    }
}

impl Witnesses for RebuildWitnesses<'_> {
    fn start_row(&mut self, vertex: usize) {
        self.left = self.raise(vertex);
        self.cursor = self.store.starts[self.left];
        self.end = self.store.starts[self.left + 1];
        self.slot = None;
    }

    fn lookup(&mut self, vertex: usize, other: usize, untouched: bool) -> Known {
        let (left, right) = (self.raise(vertex), self.raise(other));
        while self.cursor < self.end && (self.store.others[self.cursor] as usize) < right {
            self.cursor += 1;
        }
        self.slot = None;
        if self.cursor >= self.end || self.store.others[self.cursor] as usize != right {
            return Known::Nothing;
        }
        self.slot = Some(self.cursor);
        let (a, b) = self.store.pairs[self.cursor];
        let (a, b) = (a as usize, b as usize);
        if (a as u32, b as u32) == NO_PAIR || a == self.vertex || b == self.vertex {
            return Known::Nothing;
        }
        let size = self.store.sizes[self.cursor];
        if untouched && size != u32::MAX {
            return Known::Fails(u64::from(size) - self.drops_member(left, right));
        }
        let lower = |v: usize| v - usize::from(v > self.vertex);
        Known::Hint((lower(a), lower(b)))
    }

    fn record(&mut self, size: u64, (a, b): (usize, usize)) {
        if let Some(slot) = self.slot {
            let right = self.store.others[slot] as usize;
            let size = size + self.drops_member(self.left, right);
            self.store.sizes[slot] = u32::try_from(size).unwrap_or(u32::MAX);
            self.store.pairs[slot] = (self.raise(a) as u32, self.raise(b) as u32);
        }
    }
}

/// Where a minimalization keeps its completion and the buffers the pass works
/// in. The vertex reinsertion pass hands the same workspace to every rebuild,
/// so a rebuild writes its rows into the allocations the one before it left.
#[derive(Default)]
struct Workspace {
    /// The completion the sweeps take edges out of.
    completion: Rows,
    scratch: Scratch,
}

/// The buffers of a minimalization other than the completion itself, kept
/// apart from it so that a sweep can borrow both at once.
#[derive(Default)]
struct Scratch {
    /// The common neighbourhood a clique test fills in.
    common: Vec<u32>,
    /// The sweep in which a removal last took an edge off each vertex, 0 for a
    /// vertex no removal has touched.
    touched: Vec<u32>,
    /// Each vertex's position in the search's numbering.
    rank: Vec<u32>,
}

/// The chordal completion of `decomposition`: every bag made a clique.
///
/// Returns `None` when `deadline` passes before every bag is in. A half-built
/// completion is not a triangulation of anything, so there is nothing to hand
/// back and the caller keeps the decomposition it had.
fn completion(
    decomposition: &TreeDecomposition,
    vertices: usize,
    deadline: Option<Instant>,
) -> Option<Rows> {
    charge_completion(decomposition, deadline)?;
    let mut completion = Rows::new(vertices);
    insert_bags(&mut completion, decomposition, &mut BagIndex::default());
    Some(completion)
}

/// The bags each vertex is in, and a mark per vertex, which completing the
/// bags reads.
#[derive(Default)]
struct BagIndex {
    /// Row starts into `bags`, one per vertex and a sentinel.
    starts: Vec<usize>,
    bags: Vec<usize>,
    /// The vertex whose row last took each vertex in.
    mark: Vec<u32>,
}

/// Make `completion`, over as many vertices as it has rows, the completion of
/// `decomposition`: each vertex's row becomes the union of the bags it is in,
/// less itself, in place of what the row held. Taking the union a vertex at a
/// time keeps the work at the bags' squares and the memory at the completion's
/// edges, where adding every pair of every bag would hold a pair once per bag
/// sharing it.
fn insert_bags(completion: &mut Rows, decomposition: &TreeDecomposition, index: &mut BagIndex) {
    let vertices = completion.rows.len();
    let BagIndex { starts, bags, mark } = index;
    starts.clear();
    starts.resize(vertices + 1, 0);
    for bag in decomposition.bags() {
        for &member in bag.vertices() {
            starts[member as usize + 1] += 1;
        }
    }
    for vertex in 0..vertices {
        starts[vertex + 1] += starts[vertex];
    }
    bags.clear();
    bags.resize(starts[vertices], 0);
    // Each start serves as its row's cursor and ends at the next row's start,
    // so the starts are moved up one place afterwards.
    for (position, bag) in decomposition.bags().iter().enumerate() {
        for &member in bag.vertices() {
            bags[starts[member as usize]] = position;
            starts[member as usize] += 1;
        }
    }
    starts.copy_within(0..vertices, 1);
    starts[0] = 0;
    mark.clear();
    mark.resize(vertices, u32::MAX);
    let all = decomposition.bags();
    for (vertex, row) in completion.rows.iter_mut().enumerate() {
        let stamp = vertex as u32;
        row.clear();
        mark[vertex] = stamp;
        for &bag in &bags[starts[vertex]..starts[vertex + 1]] {
            for &member in all[bag].vertices() {
                if mark[member as usize] != stamp {
                    mark[member as usize] = stamp;
                    row.push(member);
                }
            }
        }
        row.sort_unstable();
    }
}

/// Take fill edges out of `completion` until none is removable, and report how
/// many went.
///
/// How many sweeps that takes is not known in advance, so `deadline` is what
/// bounds the loop. It is read on the pacer's stride, which counts the word
/// scanning each edge test charges, and a sweep cut short leaves the edges it
/// already dropped out: taking a removable edge out of a chordal graph leaves
/// it chordal, so a partly minimalized completion is a triangulation like any
/// other, only with fewer edges gone than a finished run would have.
///
/// A sweep after the first tests only the edges that could have changed
/// answer. Dropping an edge `uv` adds nothing to any common neighbourhood: the
/// only neighbourhoods it changes at all are those of pairs `u` or `v` belongs
/// to, which it shrinks. So an edge whose endpoints have both gone untouched
/// since its last test would fail that test again, and the sweep passes over
/// it. The last sweep, which by construction removes nothing, is the one that
/// gains most from this.
///
/// `original` holds the graph's own edges, which the sweep never drops;
/// `raise` maps a vertex of `completion` to its id in `original`.
/// `edge_count` is how many such edges there are, the work reading them is
/// charged as.
fn minimalize(
    completion: &mut Rows,
    edge_count: usize,
    original: &Rows,
    raise: impl Fn(usize) -> usize,
    witnesses: &mut impl Witnesses,
    scratch: &mut Scratch,
    deadline: Option<Instant>,
) -> usize {
    let vertices = completion.rows.len();
    let words = completion.words();
    crate::meter::charge(edge_count as u64);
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
            let original_row = original.row(raise(vertex));
            let mut original_cursor = 0;
            // `vertex` itself and everything below it: those pairs are tested
            // from their smaller endpoint instead.
            let mut position =
                completion.rows[vertex].partition_point(|&other| other as usize <= vertex);
            // A removal below takes only the entry being tested out of this
            // row, so the walk stays where it is after one.
            while let Some(&other) = completion.rows[vertex].get(position) {
                let other = other as usize;
                position += 1;
                // An endpoint touched in pass p is retested in pass p and in
                // pass p + 1: an edge tested earlier in pass p saw the
                // neighbourhood as it was before that removal.
                if touched[vertex] + 2 <= pass && touched[other] + 2 <= pass {
                    continue;
                }
                let raised_other = raise(other) as u32;
                original_cursor = seek(original_row, original_cursor, raised_other);
                if original_row.get(original_cursor) == Some(&raised_other) {
                    original_cursor += 1;
                    continue;
                }
                if pacer.due() && expired(deadline) {
                    return removed + removed_this_pass;
                }
                let untouched = touched[vertex] == 0 && touched[other] == 0;
                let hint = match witnesses.lookup(vertex, other, untouched) {
                    Known::Fails(size) => {
                        // What the test would have charged for its rows.
                        crate::meter::charge(size.saturating_mul(words as u64));
                        continue;
                    }
                    Known::Hint(pair) => Some(pair),
                    Known::Nothing => None,
                };
                match common_neighbourhood_is_clique(completion, vertex, other, common, hint) {
                    (_, None) => {
                        completion.remove(vertex, other);
                        position -= 1;
                        touched[vertex] = pass;
                        touched[other] = pass;
                        removed_this_pass += 1;
                    }
                    (size, Some((a, b))) => {
                        if untouched && touched[a] == 0 && touched[b] == 0 {
                            witnesses.record(size, (a, b));
                        }
                    }
                }
            }
        }
        removed += removed_this_pass;
        if removed_this_pass == 0 {
            return removed;
        }
    }
}

/// The decomposition whose bags are the cliques a perfect elimination ordering
/// of `completion` produces.
fn decompose_completion(
    completion: &Rows,
    vertices: usize,
    scratch: &mut Scratch,
    deadline: Option<Instant>,
) -> Option<TreeDecomposition> {
    // The search reads the rows where they are. Each is still charged, and the
    // deadline read, as [`rebuild_units`] prices a row read, so the pass stops
    // where its reserve says it will.
    let mut pacer = DeadlinePacer::new();
    for _ in 0..vertices {
        crate::meter::charge(completion.words() as u64);
        if pacer.due() && expired(deadline) {
            return None;
        }
    }
    let adjacency = &completion.rows[..vertices];
    let selected = cardinality_search(adjacency, Reach::Neighbours, deadline)?;
    let rank = &mut scratch.rank;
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
/// The pass holds the graph and the completion as one neighbour list per
/// vertex, so its memory follows the edges the bags complete to. Above 92,672
/// vertices it declines and returns `decomposition` untouched.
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
    let vertices = graph.num_vertices() as usize;
    if vertices == 0 || !minimalize_fits(decomposition, graph, deadline) {
        return None;
    }
    let mut work = Workspace {
        completion: completion(decomposition, vertices, deadline)?,
        scratch: Scratch::default(),
    };
    let original = Rows::of(graph);
    refine_completion(
        &mut work,
        vertices,
        graph.edges().len(),
        &original,
        |vertex| vertex,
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
fn completion_fits(vertices: usize) -> bool {
    vertices <= MAX_VERTICES
}

/// What the vertex reinsertion pass shares across its rebuilds: the edges of
/// the graph, and the completion of the tree the rebuilds start from, both
/// in the graph's own ids. Each rebuild derives its completion from the
/// second by dropping one vertex instead of completing its bags again.
pub(super) struct SharedCompletion {
    original: Rows,
    completion: Rows,
    witnesses: FillWitnesses,
    /// What the completion is written through, kept from one call to the next
    /// rather than allocated per call.
    bags: BagIndex,
    /// Where each rebuild minimalizes, kept from one rebuild to the next.
    work: Workspace,
}

impl SharedCompletion {
    pub(super) fn new(graph: &Graph) -> Self {
        Self {
            original: Rows::of(graph),
            completion: Rows::new(graph.num_vertices() as usize),
            bags: BagIndex::default(),
            witnesses: FillWitnesses::default(),
            work: Workspace::default(),
        }
    }

    /// Complete the bags of `decomposition`, the tree the next rebuilds start
    /// from, in place of whatever was completed before.
    pub(super) fn complete(&mut self, decomposition: &TreeDecomposition) {
        insert_bags(&mut self.completion, decomposition, &mut self.bags);
        self.witnesses.rebuild(&self.completion, &self.original);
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
    let vertices = decomposition.num_vertices() as usize;
    if vertices == 0 {
        return None;
    }
    charge_completion(decomposition, deadline)?;
    // The fields are taken apart so that the rebuild can read the round's
    // completion while it writes its own into the workspace beside it.
    let SharedCompletion {
        original,
        completion,
        witnesses,
        work,
        // The bag index belongs to `complete`, which has already run.
        bags: _,
    } = shared;
    completion.write_without_vertex(vertex as usize, &mut work.completion);
    let raise = |v: usize| v + usize::from(v >= vertex as usize);
    let original: &Rows = original;
    let mut witnesses = RebuildWitnesses {
        store: witnesses,
        dropped: completion.row(vertex as usize),
        vertex: vertex as usize,
        left: 0,
        cursor: 0,
        end: 0,
        slot: None,
    };
    refine_completion(
        work,
        vertices,
        edge_count,
        original,
        raise,
        &mut witnesses,
        deadline,
    )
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
fn refine_completion(
    work: &mut Workspace,
    vertices: usize,
    edge_count: usize,
    original: &Rows,
    raise: impl Fn(usize) -> usize,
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
        minimalize(
            completion,
            edge_count,
            original,
            raise,
            witnesses,
            scratch,
            sweep_deadline,
        )
    };
    if removed == 0 {
        return None;
    }
    decompose_completion(completion, vertices, scratch, deadline)
}

/// What rebuilding the bags from a completion of `vertices` vertices and
/// `edges` edges costs, in the units the loops charge: the search scans every
/// vertex once per step and walks the edges, counted at four units an edge.
fn rebuild_units(vertices: u64, edges: u64) -> u64 {
    vertices
        .saturating_mul(vertices)
        .saturating_add(edges.saturating_mul(4))
}
