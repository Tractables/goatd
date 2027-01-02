//! Sparse sorted neighbour-list adjacency storage for triangulation minimalization.

use std::time::Instant;

use super::witnesses::FillWitnesses;
use super::{Adjacency, EdgeAction, Scratch, decompose_adjacency};
use crate::deadline::expired;
use crate::elimination::execution::DeadlinePacer;
use crate::{Graph, TreeDecomposition};

/// A graph as one ascending neighbour list per vertex.
///
/// The passes charge reading a row as a word per 64 vertices of the graph,
/// whatever the row holds: the unit their deadlines and projections are set in.
#[derive(Default)]
pub(super) struct Rows {
    pub(super) rows: Vec<Vec<u32>>,
}

impl Rows {
    pub(super) fn new(vertices: usize) -> Self {
        Self {
            rows: vec![Vec::new(); vertices],
        }
    }

    /// The edges of `graph`, less its loops.
    pub(super) fn of(graph: &Graph) -> Self {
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
    #[inline]
    fn words(&self) -> usize {
        self.rows.len().div_ceil(64)
    }

    #[inline]
    pub(super) fn row(&self, vertex: usize) -> &[u32] {
        &self.rows[vertex]
    }

    #[inline]
    pub(super) fn contains(&self, vertex: usize, other: usize) -> bool {
        self.rows[vertex].binary_search(&(other as u32)).is_ok()
    }

    #[inline]
    fn remove(&mut self, vertex: usize, other: usize) {
        for (row, gone) in [(vertex, other), (other, vertex)] {
            let row = &mut self.rows[row];
            if let Ok(position) = row.binary_search(&(gone as u32)) {
                row.remove(position);
            }
        }
    }
}

impl Adjacency for Rows {
    type BagScratch = BagIndex;
    type Common = Vec<u32>;
    type DecomposeScratch = ();
    type Row<'a> = &'a [u32];

    fn new(vertices: usize) -> Self {
        Self::new(vertices)
    }

    fn of(graph: &Graph) -> Self {
        Self::of(graph)
    }

    #[inline]
    fn num_vertices(&self) -> usize {
        self.rows.len()
    }

    #[inline]
    fn row_view(&self, vertex: usize) -> Self::Row<'_> {
        self.row(vertex)
    }

    fn edges(&self) -> u64 {
        crate::meter::charge((self.rows.len() * self.words()) as u64);
        self.rows.iter().map(|row| row.len() as u64).sum::<u64>() / 2
    }

    fn insert_bags(&mut self, decomposition: &TreeDecomposition, index: &mut Self::BagScratch) {
        insert_bags_rows(self, decomposition, index);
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
    fn write_without_vertex(&self, vertex: usize, into: &mut Self) {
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

    fn populate_fill_witnesses(&self, original: &Self, witnesses: &mut FillWitnesses) {
        witnesses.starts.clear();
        witnesses.others.clear();
        for (vertex, row) in self.rows.iter().enumerate() {
            witnesses.starts.push(witnesses.others.len());
            let given = original.row(vertex);
            let above = row.partition_point(|&other| other as usize <= vertex);
            let mut cursor = 0;
            for &other in &row[above..] {
                cursor = seek(given, cursor, other);
                if given.get(cursor) != Some(&other) {
                    witnesses.others.push(other);
                }
            }
        }
        witnesses.finish();
    }

    #[inline]
    fn prepare_common(&self, _common: &mut Self::Common) {}

    #[inline]
    fn sweep_row<F>(
        &mut self,
        vertex: usize,
        original: &Self,
        dropped: Option<usize>,
        touched: &mut [u32],
        pass: u32,
        mut visit: F,
    ) -> bool
    where
        F: FnMut(&Self, usize, &[u32]) -> EdgeAction,
    {
        let threshold = dropped.unwrap_or(usize::MAX);
        let raise = |v: usize| v + usize::from(v >= threshold);
        let original_row = original.row(raise(vertex));
        let mut original_cursor = 0;
        // `vertex` itself and everything below it: those pairs are tested from
        // their smaller endpoint instead.
        let mut position = self.rows[vertex].partition_point(|&other| other as usize <= vertex);
        // A removal below takes only the entry being tested out of this row,
        // so the walk stays where it is after one.
        while let Some(&other) = self.rows[vertex].get(position) {
            let other = other as usize;
            position += 1;
            if touched[vertex] + 2 <= pass && touched[other] + 2 <= pass {
                continue;
            }
            let raised_other = raise(other) as u32;
            original_cursor = seek(original_row, original_cursor, raised_other);
            if original_row.get(original_cursor) == Some(&raised_other) {
                original_cursor += 1;
                continue;
            }
            match visit(self, other, touched) {
                EdgeAction::Keep => {}
                EdgeAction::Remove => {
                    self.remove(vertex, other);
                    position -= 1;
                    touched[vertex] = pass;
                    touched[other] = pass;
                }
                EdgeAction::Stop => return true,
            }
        }
        false
    }

    #[inline]
    fn common_neighbourhood_is_clique(
        &self,
        left: usize,
        right: usize,
        common: &mut Self::Common,
        hint: Option<(usize, usize)>,
    ) -> (u64, Option<(usize, usize)>) {
        intersect(self.row(left), self.row(right), common);
        let common: &[u32] = common;
        let size = common.len() as u64;
        crate::meter::charge(size.saturating_mul(self.words() as u64));
        debug_assert!(hint.is_none_or(|(a, b)| a != b));
        let holds = |vertex: usize| common.binary_search(&(vertex as u32)).is_ok();
        if let Some((a, b)) = hint
            && holds(a)
            && holds(b)
            && !self.contains(a, b)
        {
            return (size, Some((a, b)));
        }
        for (position, &member) in common.iter().enumerate() {
            let index = member as usize;
            if let Some(other) =
                first_missing_common_neighbour_rows(&common[position + 1..], self.row(index))
            {
                return (size, Some((index, other)));
            }
        }
        (size, None)
    }

    fn decompose_completion(
        &self,
        vertices: usize,
        scratch: &mut Scratch<Self>,
        deadline: Option<Instant>,
    ) -> Option<TreeDecomposition> {
        // The search reads the rows where they are. Each is still charged, and
        // the deadline read, as `rebuild_units` prices a row read, so the
        // pass stops where its reserve says it will.
        let mut pacer = DeadlinePacer::new();
        for _ in 0..vertices {
            crate::meter::charge(self.words() as u64);
            if pacer.due() && expired(deadline) {
                return None;
            }
        }
        decompose_adjacency(
            &self.rows[..vertices],
            &mut scratch.rank,
            &mut pacer,
            deadline,
        )
    }
}

/// The first position at or after `from` whose entry in the ascending `row` is
/// not below `target`, found by doubling steps and then a binary search, so a
/// walk over a short list against a long row reads little of the row.
#[inline]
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
#[inline]
pub(super) fn intersect(left: &[u32], right: &[u32], into: &mut Vec<u32>) {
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

/// The first member of ascending `later` that ascending `row` lacks.
///
/// Because `common` is ascending and [`Rows`] is symmetric, by the time
/// [`Adjacency::common_neighbourhood_is_clique`] reaches `common[position]`,
/// every earlier member of `common` is already known to be adjacent to it;
/// only `common[position + 1..]` can hold a missing neighbour.
#[inline]
fn first_missing_common_neighbour_rows(later: &[u32], row: &[u32]) -> Option<usize> {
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

/// The bags each vertex is in, and a mark per vertex, which completing the
/// bags into [`Rows`] reads.
#[derive(Default)]
pub(super) struct BagIndex {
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
fn insert_bags_rows(
    completion: &mut Rows,
    decomposition: &TreeDecomposition,
    index: &mut BagIndex,
) {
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
