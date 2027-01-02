//! Dense flat 64-bit word adjacency matrix for triangulation minimalization.

use std::time::Instant;

use super::witnesses::FillWitnesses;
use super::{Adjacency, EdgeAction, Scratch, decompose_adjacency};
use crate::deadline::expired;
use crate::elimination::execution::DeadlinePacer;
use crate::{Graph, TreeDecomposition};

/// A graph as one bitset row per vertex, stored flat in row-major order.
#[derive(Default)]
pub(super) struct BitMatrix {
    rows: Vec<u64>,
    vertices: usize,
    words: usize,
}

impl BitMatrix {
    pub(super) fn new(vertices: usize) -> Self {
        let words = vertices.div_ceil(64);
        Self {
            rows: vec![0; vertices * words],
            vertices,
            words,
        }
    }

    /// The edges of `graph`, less its loops.
    pub(super) fn of(graph: &Graph) -> Self {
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
    pub(super) fn row(&self, vertex: usize) -> &[u64] {
        &self.rows[vertex * self.words..(vertex + 1) * self.words]
    }

    #[inline]
    pub(super) fn contains(&self, vertex: usize, other: usize) -> bool {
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
    pub(super) fn members(row: &[u64], into: &mut Vec<u32>) {
        into.clear();
        for (index, &word) in row.iter().enumerate() {
            let mut bits = word;
            while bits != 0 {
                into.push((index * 64 + bits.trailing_zeros() as usize) as u32);
                bits &= bits - 1;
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

    #[inline]
    fn num_vertices(&self) -> usize {
        self.vertices
    }

    #[inline]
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

    #[inline]
    fn prepare_common(&self, common: &mut Self::Common) {
        common.clear();
        common.resize(self.words, 0);
    }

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
        let base = vertex * self.words;
        let first = vertex / 64;
        let original_row = original.row(vertex + usize::from(dropped.is_some_and(|d| vertex >= d)));
        for word in first..self.words {
            let orig = match dropped {
                None => original_row[word],
                Some(d) => word_without(original_row, word, d),
            };
            let mut bits = self.rows[base + word] & !orig;
            if word == first {
                // `vertex` itself and everything below it: those pairs are
                // tested from their smaller endpoint instead.
                bits &= (!1u64) << (vertex % 64);
            }
            // A removal below clears bits of this row, but only the bit of the
            // member being tested, which this walk has already taken out of
            // `bits`.
            while bits != 0 {
                let other = word * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if touched[vertex] + 2 <= pass && touched[other] + 2 <= pass {
                    continue;
                }
                match visit(self, other, touched) {
                    EdgeAction::Keep => {}
                    EdgeAction::Remove => {
                        self.remove(vertex, other);
                        touched[vertex] = pass;
                        touched[other] = pass;
                    }
                    EdgeAction::Stop => return true,
                }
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
}
