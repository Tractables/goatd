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
    fn row_view(&self, vertex: usize) -> Self::Row<'_>;
    fn edges(&self) -> u64;
    fn insert_bags(&mut self, decomposition: &TreeDecomposition, scratch: &mut Self::BagScratch);
    fn write_without_vertex(&self, vertex: usize, into: &mut Self);
    fn populate_fill_witnesses(&self, original: &Self, witnesses: &mut FillWitnesses);
    fn minimalize<W: Witnesses>(
        &mut self,
        edge_count: usize,
        original: &Self,
        dropped: Option<usize>,
        witnesses: &mut W,
        scratch: &mut Scratch<Self>,
        deadline: Option<Instant>,
    ) -> usize;
    fn decompose_completion(
        &self,
        vertices: usize,
        scratch: &mut Scratch<Self>,
        deadline: Option<Instant>,
    ) -> Option<TreeDecomposition>;

    #[cfg(test)]
    fn to_lists(&self) -> Vec<Vec<u32>>;
}

/// A graph as one bitset row per vertex, stored flat in row-major order.
#[derive(Default)]
struct BitMatrix {
    rows: Vec<u64>,
    vertices: usize,
    words: usize,
}

impl BitMatrix {
    fn new(vertices: usize) -> Self {
        let words = vertices.div_ceil(64);
        Self {
            rows: vec![0; vertices * words],
            vertices,
            words,
        }
    }

    /// The edges of `graph`, less its loops.
    fn of(graph: &Graph) -> Self {
        let mut matrix = Self::new(graph.num_vertices() as usize);
        for &(left, right) in graph.edges() {
            if left != right {
                matrix.insert(left as usize, right as usize);
            }
        }
        matrix
    }

    /// Give the matrix room for `vertices` vertices, for a caller that goes on
    /// to write every word. What the rows held before is left where it is.
    fn resize_rows(&mut self, vertices: usize) {
        self.vertices = vertices;
        self.words = vertices.div_ceil(64);
        self.rows.resize(vertices * self.words, 0);
    }

    #[inline]
    fn row(&self, vertex: usize) -> &[u64] {
        &self.rows[vertex * self.words..(vertex + 1) * self.words]
    }

    #[inline]
    fn contains(&self, vertex: usize, other: usize) -> bool {
        self.rows[vertex * self.words + other / 64] & (1u64 << (other % 64)) != 0
    }

    #[inline]
    fn insert(&mut self, vertex: usize, other: usize) {
        self.rows[vertex * self.words + other / 64] |= 1u64 << (other % 64);
        self.rows[other * self.words + vertex / 64] |= 1u64 << (vertex % 64);
    }

    #[inline]
    fn remove(&mut self, vertex: usize, other: usize) {
        self.rows[vertex * self.words + other / 64] &= !(1u64 << (other % 64));
        self.rows[other * self.words + vertex / 64] &= !(1u64 << (vertex % 64));
    }

    /// Add every pair of `bag` as an edge, which is what completing a bag of a
    /// decomposition to a clique means.
    ///
    /// `mask` is scratch of one word per 64 vertices, all zero on entry and
    /// zero again on return. A wide bag is turned into that mask once and the
    /// mask is then merged into each member's row, which is a word per member
    /// over the range the bag spans rather than an insert per pair. A bag with
    /// few members for the range it covers has fewer pairs than that comes to,
    /// and takes them one at a time. Either way the same edges go in.
    fn insert_clique(&mut self, bag: &[u32], mask: &mut [u64]) {
        let (Some(&low), Some(&high)) = (bag.iter().min(), bag.iter().max()) else {
            return;
        };
        let (low, high) = (low as usize / 64, high as usize / 64);
        if bag.len() < 2 * (high + 1 - low) {
            for (position, &left) in bag.iter().enumerate() {
                for &right in &bag[position + 1..] {
                    if left != right {
                        self.insert(left as usize, right as usize);
                    }
                }
            }
            return;
        }
        for &member in bag {
            mask[member as usize / 64] |= 1u64 << (member % 64);
        }
        for &member in bag {
            let member = member as usize;
            let bit = 1u64 << (member % 64);
            // A vertex is not its own neighbour, so its bit comes out of the
            // mask while its own row is merged.
            mask[member / 64] &= !bit;
            let start = member * self.words;
            let row = &mut self.rows[start + low..=start + high];
            for (word, &source) in row.iter_mut().zip(&mask[low..=high]) {
                *word |= source;
            }
            mask[member / 64] |= bit;
        }
        for &member in bag {
            mask[member as usize / 64] = 0;
        }
    }

    /// The vertices of `row`, in ascending order.
    fn members(row: &[u64], into: &mut Vec<u32>) {
        into.clear();
        for (index, &word) in row.iter().enumerate() {
            let mut bits = word;
            while bits != 0 {
                into.push((index * 64 + bits.trailing_zeros() as usize) as u32);
                bits &= bits - 1;
            }
        }
    }

    /// Whether the common neighbourhood of `left` and `right` is a clique:
    /// the size of that neighbourhood, and the lowest non-adjacent pair when it
    /// is not a clique.
    fn common_neighbourhood_is_clique(
        &self,
        left: usize,
        right: usize,
        common: &mut Vec<u64>,
        hint: Option<(usize, usize)>,
    ) -> (u64, Option<(usize, usize)>) {
        if common.len() != self.words {
            common.resize(self.words, 0);
        }
        let left_row = self.row(left);
        let right_row = self.row(right);
        let mut size = 0u64;
        let mut first_word = self.words;
        let mut last_word = 0usize;
        for (word, ((out, &in_left), &in_right)) in
            common.iter_mut().zip(left_row).zip(right_row).enumerate()
        {
            let both = in_left & in_right;
            *out = both;
            if both != 0 {
                if first_word == self.words {
                    first_word = word;
                }
                last_word = word;
                size += u64::from(both.count_ones());
            }
        }
        crate::meter::charge(size.saturating_mul(self.words as u64));
        debug_assert!(hint.is_none_or(|(a, b)| a != b));
        if size <= 1 {
            return (size, None);
        }
        if let Some((a, b)) = hint
            && common[a / 64] & (1u64 << (a % 64)) != 0
            && common[b / 64] & (1u64 << (b % 64)) != 0
            && !self.contains(a, b)
        {
            return (size, Some((a, b)));
        }
        // Walk the words and bits of `common` directly without materialising a
        // vertex list.
        let end_word = last_word + 1;
        for member_word in first_word..end_word {
            let mut bits = common[member_word];
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                // The last member of `common` has no higher member left to pair
                // with; every lower member already verified adjacency to it.
                if bits == 0 && member_word == last_word {
                    return (size, None);
                }
                let index = member_word * 64 + bit;
                let row = self.row(index);
                if let Some(other) =
                    first_missing_common_neighbour_bits(common, row, member_word, bit, end_word)
                {
                    return (size, Some((index, other)));
                }
            }
        }
        (size, None)
    }

    fn minimalize_with<W: Witnesses>(
        &mut self,
        edge_count: usize,
        original_word: impl Fn(usize, usize) -> u64,
        witnesses: &mut W,
        scratch: &mut Scratch<Self>,
        deadline: Option<Instant>,
    ) -> usize {
        let vertices = self.vertices;
        let words = self.words;
        crate::meter::charge(edge_count as u64);
        let common = &mut scratch.common;
        common.clear();
        common.resize(words, 0);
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
                let base = vertex * words;
                let first = vertex / 64;
                witnesses.start_row(vertex);
                for word in first..words {
                    let mut bits = self.rows[base + word] & !original_word(vertex, word);
                    if word == first {
                        // `vertex` itself and everything below it: those pairs
                        // are tested from their smaller endpoint instead.
                        bits &= (!1u64) << (vertex % 64);
                    }
                    // A removal below clears bits of this row, but only the bit
                    // of the member being tested, which this walk has already
                    // taken out of `bits`.
                    while bits != 0 {
                        let other = word * 64 + bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        // An endpoint touched in pass p is retested in pass p
                        // and in pass p + 1: an edge tested earlier in pass p
                        // saw the neighbourhood as it was before that removal.
                        if touched[vertex] + 2 <= pass && touched[other] + 2 <= pass {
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
                        match self.common_neighbourhood_is_clique(vertex, other, common, hint) {
                            (_, None) => {
                                self.remove(vertex, other);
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
            }
            removed += removed_this_pass;
            if removed_this_pass == 0 {
                return removed;
            }
        }
    }
}

/// The lowest member of `common` strictly above `member_word * 64 + bit` that
/// `row` lacks.
///
/// Because `common` is scanned in ascending order and [`BitMatrix`] is
/// symmetric, every lower member of `common` is already known to be adjacent to
/// `member_word * 64 + bit`.
#[inline]
fn first_missing_common_neighbour_bits(
    common: &[u64],
    row: &[u64],
    member_word: usize,
    bit: usize,
    end_word: usize,
) -> Option<usize> {
    let absent_here = (common[member_word] & ((!1u64) << bit)) & !row[member_word];
    if absent_here != 0 {
        return Some(member_word * 64 + absent_here.trailing_zeros() as usize);
    }
    for (offset, (&wanted, &present)) in common[member_word + 1..end_word]
        .iter()
        .zip(&row[member_word + 1..end_word])
        .enumerate()
    {
        let absent = wanted & !present;
        if absent != 0 {
            return Some((member_word + 1 + offset) * 64 + absent.trailing_zeros() as usize);
        }
    }
    None
}

/// Word `index` of `row` as it reads with `vertex` taken out and the ids
/// above it lowered by one: bits above `vertex` move down one place, and the
/// bit that enters at the top comes from the next word.
#[inline]
fn word_without(row: &[u64], index: usize, vertex: usize) -> u64 {
    let source = |index: usize| row.get(index).copied().unwrap_or(0);
    let word_v = vertex / 64;
    if index < word_v {
        return source(index);
    }
    let here = source(index);
    let shifted = (here >> 1) | (source(index + 1) << 63);
    if index == word_v {
        let below = (1u64 << (vertex % 64)) - 1;
        (here & below) | (shifted & !below)
    } else {
        shifted
    }
}

impl Adjacency for BitMatrix {
    type BagScratch = Vec<u64>;
    type Common = Vec<u64>;
    type DecomposeScratch = Vec<Vec<u32>>;
    type Row<'a> = &'a [u64];

    fn new(vertices: usize) -> Self {
        Self::new(vertices)
    }

    fn of(graph: &Graph) -> Self {
        Self::of(graph)
    }

    fn row_view(&self, vertex: usize) -> Self::Row<'_> {
        self.row(vertex)
    }

    fn edges(&self) -> u64 {
        crate::meter::charge((self.vertices * self.words) as u64);
        self.rows
            .iter()
            .map(|word| u64::from(word.count_ones()))
            .sum::<u64>()
            / 2
    }

    fn insert_bags(&mut self, decomposition: &TreeDecomposition, mask: &mut Self::BagScratch) {
        self.rows.fill(0);
        mask.resize(self.words, 0);
        mask.fill(0);
        for bag in decomposition.bags() {
            self.insert_clique(bag.vertices(), mask);
        }
    }

    fn write_without_vertex(&self, vertex: usize, into: &mut Self) {
        let next_vertices = self.vertices.saturating_sub(1);
        into.resize_rows(next_vertices);
        if next_vertices == 0 {
            return;
        }
        let word_v = vertex / 64;
        let below = (1u64 << (vertex % 64)) - 1;
        let target_words = into.words;
        for (row_index, target) in (0..self.vertices)
            .filter(|&row| row != vertex)
            .zip(into.rows.chunks_exact_mut(target_words))
        {
            let row = self.row(row_index);
            if word_v >= target_words {
                target.copy_from_slice(&row[..target_words]);
                continue;
            }
            // The words below the dropped vertex's own word hold no bit that
            // moves, so they are copied directly.
            target[..word_v].copy_from_slice(&row[..word_v]);
            let here = row[word_v];
            let next = row.get(word_v + 1).copied().unwrap_or(0);
            let shifted = (here >> 1) | (next << 63);
            target[word_v] = (here & below) | (shifted & !below);
            let tail_start = word_v + 1;
            if tail_start < target_words {
                let last = target_words - 1;
                for (dest, pair) in target[tail_start..last]
                    .iter_mut()
                    .zip(row[tail_start..].windows(2))
                {
                    *dest = (pair[0] >> 1) | (pair[1] << 63);
                }
                let next = row.get(last + 1).copied().unwrap_or(0);
                target[last] = (row[last] >> 1) | (next << 63);
            }
        }
    }

    fn populate_fill_witnesses(&self, original: &Self, witnesses: &mut FillWitnesses) {
        witnesses.starts.clear();
        witnesses.others.clear();
        for vertex in 0..self.vertices {
            witnesses.starts.push(witnesses.others.len());
            let first = vertex / 64;
            let fill = self.row(vertex).iter().zip(original.row(vertex));
            for (word, (&filled, &given)) in fill.enumerate().skip(first) {
                let mut bits = filled & !given;
                if word == first {
                    bits &= (!1u64) << (vertex % 64);
                }
                while bits != 0 {
                    witnesses
                        .others
                        .push((word * 64 + bits.trailing_zeros() as usize) as u32);
                    bits &= bits - 1;
                }
            }
        }
        witnesses.finish();
    }

    fn minimalize<W: Witnesses>(
        &mut self,
        edge_count: usize,
        original: &Self,
        dropped: Option<usize>,
        witnesses: &mut W,
        scratch: &mut Scratch<Self>,
        deadline: Option<Instant>,
    ) -> usize {
        match dropped {
            None => self.minimalize_with(
                edge_count,
                |row, word| original.row(row)[word],
                witnesses,
                scratch,
                deadline,
            ),
            Some(dropped) => self.minimalize_with(
                edge_count,
                |row, word| {
                    let raised = row + usize::from(row >= dropped);
                    word_without(original.row(raised), word, dropped)
                },
                witnesses,
                scratch,
                deadline,
            ),
        }
    }

    fn decompose_completion(
        &self,
        vertices: usize,
        scratch: &mut Scratch<Self>,
        deadline: Option<Instant>,
    ) -> Option<TreeDecomposition> {
        let adjacency = &mut scratch.decompose;
        // The rows are read into whatever each already holds, so a pass that
        // rebuilds one vertex after another allocates a row once.
        adjacency.resize_with(vertices, Vec::new);
        adjacency.truncate(vertices);
        let mut pacer = DeadlinePacer::new();
        for (vertex, row) in adjacency.iter_mut().enumerate() {
            crate::meter::charge(self.words as u64);
            if pacer.due() && expired(deadline) {
                return None;
            }
            Self::members(self.row(vertex), row);
        }
        decompose_adjacency(adjacency, &mut scratch.rank, &mut pacer, deadline)
    }

    #[cfg(test)]
    fn to_lists(&self) -> Vec<Vec<u32>> {
        (0..self.vertices)
            .map(|vertex| {
                let mut list = Vec::new();
                Self::members(self.row(vertex), &mut list);
                list
            })
            .collect()
    }
}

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

    /// Whether the common neighbourhood of `left` and `right` is a clique,
    /// which is what makes the edge between them removable without breaking
    /// chordality: the size of that neighbourhood, and two of its members that
    /// are not adjacent when it is not a clique.
    ///
    /// `hint` is such a pair from an earlier test of the same edge: when both
    /// are still in the neighbourhood and still not adjacent the answer is
    /// known without walking the members. The test charges the same either way;
    /// only the order it looks in changes, and every order gives the same
    /// answer.
    fn common_neighbourhood_is_clique(
        &self,
        left: usize,
        right: usize,
        common: &mut Vec<u32>,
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

    fn minimalize_with<W: Witnesses>(
        &mut self,
        edge_count: usize,
        original: &Rows,
        raise: impl Fn(usize) -> usize,
        witnesses: &mut W,
        scratch: &mut Scratch<Self>,
        deadline: Option<Instant>,
    ) -> usize {
        let vertices = self.rows.len();
        let words = self.words();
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
                // `vertex` itself and everything below it: those pairs are
                // tested from their smaller endpoint instead.
                let mut position =
                    self.rows[vertex].partition_point(|&other| other as usize <= vertex);
                // A removal below takes only the entry being tested out of this
                // row, so the walk stays where it is after one.
                while let Some(&other) = self.rows[vertex].get(position) {
                    let other = other as usize;
                    position += 1;
                    // An endpoint touched in pass p is retested in pass p and
                    // in pass p + 1: an edge tested earlier in pass p saw the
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
                    match self.common_neighbourhood_is_clique(vertex, other, common, hint) {
                        (_, None) => {
                            self.remove(vertex, other);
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

    fn minimalize<W: Witnesses>(
        &mut self,
        edge_count: usize,
        original: &Self,
        dropped: Option<usize>,
        witnesses: &mut W,
        scratch: &mut Scratch<Self>,
        deadline: Option<Instant>,
    ) -> usize {
        match dropped {
            None => self.minimalize_with(edge_count, original, |v| v, witnesses, scratch, deadline),
            Some(dropped) => self.minimalize_with(
                edge_count,
                original,
                |v| v + usize::from(v >= dropped),
                witnesses,
                scratch,
                deadline,
            ),
        }
    }

    fn decompose_completion(
        &self,
        vertices: usize,
        scratch: &mut Scratch<Self>,
        deadline: Option<Instant>,
    ) -> Option<TreeDecomposition> {
        // The search reads the rows where they are. Each is still charged, and
        // the deadline read, as [`rebuild_units`] prices a row read, so the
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

    #[cfg(test)]
    fn to_lists(&self) -> Vec<Vec<u32>> {
        self.rows.clone()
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

/// The first member of ascending `later` that ascending `row` lacks.
///
/// Because `common` is ascending and [`Rows`] is symmetric, by the time
/// [`Rows::common_neighbourhood_is_clique`] reaches `common[position]`, every
/// earlier member of `common` is already known to be adjacent to it; only
/// `common[position + 1..]` can hold a missing neighbour.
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
    fn finish(&mut self) {
        self.starts.push(self.others.len());
        self.sizes.clear();
        self.sizes.resize(self.others.len(), u32::MAX);
        self.pairs.clear();
        self.pairs.resize(self.others.len(), NO_PAIR);
    }
}

/// [`FillWitnesses`] read from a sweep over `completion` less `vertex`,
/// whose ids above it sit one lower.
struct RebuildWitnesses<'a, R> {
    store: &'a mut FillWitnesses,
    /// The dropped vertex's row of the round's completion.
    dropped: R,
    vertex: usize,
    /// The row being swept, in the graph's ids, and the cursor over its
    /// entries.
    left: usize,
    cursor: usize,
    end: usize,
    /// The store entry of the edge last looked up, when it has one.
    slot: Option<usize>,
}

impl<R: RowView> RebuildWitnesses<'_, R> {
    fn raise(&self, v: usize) -> usize {
        v + usize::from(v >= self.vertex)
    }

    /// Whether the dropped vertex is a common neighbour of `left` and
    /// `right` in the round's completion, in the graph's ids.
    fn drops_member(&self, left: usize, right: usize) -> u64 {
        u64::from(self.dropped.has(left) && self.dropped.has(right))
    }
}

impl<R: RowView> Witnesses for RebuildWitnesses<'_, R> {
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

#[cfg(test)]
fn minimalize_at_with<A: Adjacency>(
    decomposition: TreeDecomposition,
    graph: &Graph,
    deadline: Option<Instant>,
) -> TreeDecomposition {
    match minimalization_candidate_with::<A>(&decomposition, graph, deadline) {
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
        let mut witnesses = RebuildWitnesses {
            store: witnesses,
            dropped: completion.row_view(vertex as usize),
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

    #[cfg(test)]
    fn new_dense(graph: &Graph) -> Self {
        Self(SharedCompletionInner::Dense(SharedState::new(graph)))
    }

    #[cfg(test)]
    fn new_sparse(graph: &Graph) -> Self {
        Self(SharedCompletionInner::Sparse(SharedState::new(graph)))
    }

    /// Complete the bags of `decomposition`, the tree the next rebuilds start
    /// from, in place of whatever was completed before.
    pub(super) fn complete(&mut self, decomposition: &TreeDecomposition) {
        match &mut self.0 {
            SharedCompletionInner::Dense(state) => state.complete(decomposition),
            SharedCompletionInner::Sparse(state) => state.complete(decomposition),
        }
    }

    #[cfg(test)]
    fn witnesses(&self) -> &FillWitnesses {
        match &self.0 {
            SharedCompletionInner::Dense(state) => &state.witnesses,
            SharedCompletionInner::Sparse(state) => &state.witnesses,
        }
    }

    #[cfg(test)]
    fn completion_contains(&self, left: usize, right: usize) -> bool {
        match &self.0 {
            SharedCompletionInner::Dense(state) => state.completion.contains(left, right),
            SharedCompletionInner::Sparse(state) => state.completion.contains(left, right),
        }
    }

    #[cfg(test)]
    fn completion_lists(&self) -> Vec<Vec<u32>> {
        match &self.0 {
            SharedCompletionInner::Dense(state) => state.completion.to_lists(),
            SharedCompletionInner::Sparse(state) => state.completion.to_lists(),
        }
    }

    #[cfg(test)]
    fn check_common_clique(
        &self,
        left: usize,
        right: usize,
    ) -> (u64, Option<(usize, usize)>, Vec<u32>) {
        match &self.0 {
            SharedCompletionInner::Dense(state) => {
                let mut common_bits = Vec::new();
                let (size, witness) = state.completion.common_neighbourhood_is_clique(
                    left,
                    right,
                    &mut common_bits,
                    None,
                );
                let mut members = Vec::new();
                BitMatrix::members(&common_bits, &mut members);
                (size, witness, members)
            }
            SharedCompletionInner::Sparse(state) => {
                let mut members = Vec::new();
                let (size, witness) = state.completion.common_neighbourhood_is_clique(
                    left,
                    right,
                    &mut members,
                    None,
                );
                (size, witness, members)
            }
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
        completion.minimalize(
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
