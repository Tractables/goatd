//! Incremental fill-score maintenance around a single vertex elimination, both
//! unweighted and vertex-weighted.

use std::time::Instant;

use crate::elimination::execution::DeadlinePacer;
use crate::elimination::graph::{EliminationGraph, PREFETCH_DISTANCE, PreparedFill, bump_stamp};
use crate::prefetch::{prefetch, prefetching};

/// Compile-time specialization between unit fill counts and vertex-weighted
/// fill counts so unweighted runs pay no weight lookups or allocations.
trait FillWeights: Copy {
    const UNIT: bool;

    fn weight(self, vertex: u32) -> u64;
}

#[derive(Clone, Copy)]
struct UnitWeights;

impl FillWeights for UnitWeights {
    const UNIT: bool = true;

    #[inline(always)]
    fn weight(self, _vertex: u32) -> u64 {
        1
    }
}

#[derive(Clone, Copy)]
struct VertexWeights<'a>(&'a [u64]);

impl FillWeights for VertexWeights<'_> {
    const UNIT: bool = false;

    #[inline(always)]
    fn weight(self, vertex: u32) -> u64 {
        self.0[vertex as usize]
    }
}

/// One neighbour's bitset row split into `N(v)` and outside `N[v]`, along with
/// the non-zero word indices of the split.
#[derive(Clone, Copy)]
struct SplitRow<'a> {
    words: &'a [u32],
    inside: &'a [u64],
    outside: &'a [u64],
}

/// The eliminated vertex's weight and pre-elimination neighbour-weight sum,
/// shared by every neighbour update in [`FillAffected::weighted_neighbour_fill`].
#[derive(Clone, Copy)]
pub(super) struct WeightedElim {
    pub(super) v_weight: u64,
    pub(super) v_nbr_weight: u64,
}

/// The fill scores an elimination disturbs, and what each of them needs.
///
/// Eliminating `v` changes two kinds of score. A vertex outside N(v) that is
/// adjacent to both ends of a fill edge loses one missing pair per such
/// edge; [`prepare`](Self::prepare) finds those and
/// [`pop_delta`](Self::pop_delta) hands them out. A neighbour `u` of `v`
/// changes in four terms, with A = N(u) \ {v} and B = N(v) \ {u}, all read
/// from the graph before the clique is filled in:
///
/// ```text
/// fill'(u) = fill(u) − nonadj(A ∩ B) + |A \ B|·|B \ A| − e(A \ B, B \ A) − |A \ B|
/// ```
///
/// nonadj(A ∩ B) is the number of `v`'s fill edges with both ends in N(u);
/// e(A \ B, B \ A) counts the edges between the neighbours `u` keeps and the
/// ones it gains, which, summed over the fill edges (u, b), is their common
/// neighbours outside N[v]. Both fall out of the one pass over the fill
/// edges that finds the outside deltas. |B \ A| is the number of fill edges
/// at `u`, which that same pass counts as it finds them, and |A \ B| follows
/// from it and the degrees; a neighbourhood known to be a clique has no
/// fill edges and reads no row at all.
///
/// The order vertices are first touched in is the order they are re-filed
/// in, which the sampled cores' draw depends on, so both passes visit the
/// fill edges and their common neighbours in the order the elimination
/// itself would have recorded them.
pub(super) struct FillAffected {
    /// N(v): by slot in bitset mode, by vertex id otherwise.
    pub(super) inside: Vec<u64>,
    /// Bitset mode only: the complement of `inside` with v's own slot
    /// cleared, so a fill edge's common neighbours split into inside and
    /// outside with one mask each and no per-word test for v.
    outside: Vec<u64>,
    /// Bitset mode only: the row of the neighbour whose fill edges are
    /// being read, masked by `inside` and by `outside`, so each of its
    /// fill edges reads one row and two masks rather than two rows and two
    /// masks.
    x_inside: Vec<u64>,
    x_outside: Vec<u64>,
    /// Bitset mode only: the words of v's row that hold a bit, and of the
    /// current neighbour's row split above, so a row hundreds of words wide
    /// with a few dozen bits is walked at the cost of its bits, not its
    /// width. Word order is kept, so the bits are visited in the order a
    /// full walk visits them.
    v_words: Vec<u32>,
    x_words: Vec<u32>,
    marker: Vec<u16>,
    stamp: u16,
    /// Fill decrease of a vertex outside N(v). Counted per bit of the
    /// common-neighbour words, so indexed the way the words are: by slot in
    /// bitset mode, by vertex id otherwise. `pop_delta` maps back once per
    /// vertex.
    delta: Vec<u64>,
    /// The indices with a non-zero `delta`, in first-touch order.
    vertices: Vec<u32>,
    /// For a neighbour `u` of `v`: |A \ B|, |B \ A|, nonadj(A ∩ B) and
    /// e(A \ B, B \ A). `inside_fill` is counted per bit and `cross` per
    /// fill edge, both indexed like `delta`; the set sizes (and weighted
    /// `gained_weight`, allocated lazily on weighted runs) are by vertex id.
    /// Read and reset by [`neighbour_fill`](Self::neighbour_fill) or
    /// [`weighted_neighbour_fill`](Self::weighted_neighbour_fill).
    kept: Vec<u32>,
    gained: Vec<u32>,
    gained_weight: Vec<u64>,
    inside_fill: Vec<u64>,
    cross: Vec<u64>,
    /// Row mode: what each neighbour gains, its share of `partners` given
    /// by `starts`, and where v sits in its row, both by position in the
    /// neighbour list. What [`fill_edges`](Self::fill_edges) hands the
    /// elimination.
    partners: Vec<u32>,
    starts: Vec<u32>,
    v_position: Vec<u32>,
}

impl FillAffected {
    pub(super) fn new(n: usize) -> Self {
        Self {
            inside: vec![0; n.div_ceil(64)],
            outside: vec![0; n.div_ceil(64)],
            x_inside: vec![0; n.div_ceil(64)],
            x_outside: vec![0; n.div_ceil(64)],
            v_words: Vec::new(),
            x_words: Vec::new(),
            marker: vec![0; n],
            stamp: 0,
            delta: vec![0; n],
            vertices: Vec::new(),
            kept: vec![0; n],
            gained: vec![0; n],
            gained_weight: Vec::new(),
            inside_fill: vec![0; n],
            cross: vec![0; n],
            partners: Vec::new(),
            starts: Vec::new(),
            v_position: Vec::new(),
        }
    }

    /// Make room for a graph of `n` vertices, keeping what is there.
    ///
    /// Every counter is left at zero by the run that used it, so the entries
    /// this adds start where a fresh scratch's would.
    pub(super) fn size_for(&mut self, n: usize) {
        let words = n.div_ceil(64);
        if self.inside.len() < words {
            self.inside.resize(words, 0);
            self.outside.resize(words, 0);
            self.x_inside.resize(words, 0);
            self.x_outside.resize(words, 0);
        }
        if self.marker.len() < n {
            self.marker.resize(n, 0);
            self.delta.resize(n, 0);
            self.kept.resize(n, 0);
            self.gained.resize(n, 0);
            self.inside_fill.resize(n, 0);
            self.cross.resize(n, 0);
        }
        debug_assert!(self.vertices.is_empty(), "a run leaves no deltas behind");
        debug_assert!(
            self.delta.iter().all(|&delta| delta == 0),
            "a run leaves no deltas behind"
        );
        debug_assert!(
            self.cross.iter().all(|&cross| cross == 0)
                && self.inside_fill.iter().all(|&fill| fill == 0)
                && self.gained_weight.iter().all(|&w| w == 0),
            "a run leaves no neighbour terms behind"
        );
    }

    /// The fill edges the last successful [`prepare`](Self::prepare) with
    /// `fill` found, for `EliminationGraph::eliminate_prepared`.
    pub(super) fn fill_edges(&self) -> PreparedFill<'_> {
        PreparedFill {
            gained: &self.gained,
            partners: &self.partners,
            starts: &self.starts,
            v_position: &self.v_position,
        }
    }

    pub(super) fn clear(&mut self) {
        for &vertex in &self.vertices {
            self.delta[vertex as usize] = 0;
        }
        self.vertices.clear();
    }

    pub(super) fn clear_neighbours(&mut self, graph: &EliminationGraph, nbrs: &[u32]) {
        let has_weights = !self.gained_weight.is_empty();
        for &u in nbrs {
            let index = Self::bit_index(graph, u);
            self.inside_fill[index] = 0;
            self.cross[index] = 0;
            let u = u as usize;
            self.kept[u] = 0;
            self.gained[u] = 0;
            if has_weights {
                self.gained_weight[u] = 0;
            }
        }
    }

    /// The set sizes of every neighbour when N(v) is a clique: nothing is
    /// gained, and what is kept is the neighbour's degree less v and its
    /// other neighbours.
    fn prepare_clique(&mut self, graph: &EliminationGraph, nbrs: &[u32]) {
        let k = nbrs.len();
        crate::meter::charge(k as u64);
        for &u in nbrs {
            self.kept[u as usize] = (graph.degree(u) - k) as u32;
            self.gained[u as usize] = 0;
        }
    }

    /// Where the per-bit counters keep vertex `u`.
    #[inline]
    fn bit_index(graph: &EliminationGraph, u: u32) -> usize {
        if graph.bitset_words > 0 {
            graph.bitset_slot_of(u)
        } else {
            u as usize
        }
    }

    #[inline]
    fn bump_stamp(&mut self) {
        bump_stamp(&mut self.stamp, &mut self.marker);
    }

    /// Record `amount` of missing-pair fill removed for the vertex at `index`,
    /// which is a slot or a vertex id of the graph this scratch was sized for.
    #[inline]
    fn add_delta(&mut self, index: u32, amount: u64) {
        debug_assert!((index as usize) < self.delta.len());
        debug_assert!(amount > 0);
        // SAFETY: the counters have one entry per vertex of the graph, which
        // is at least one per slot, and every index passed in is one or the
        // other, read from the graph's own rows.
        let delta = unsafe { self.delta.get_unchecked_mut(index as usize) };
        let first = *delta == 0;
        *delta += amount;
        if first {
            self.vertices.push(index);
        }
    }

    fn mark_inside(&mut self, vertex: u32) {
        let vertex = vertex as usize;
        self.inside[vertex >> 6] |= 1u64 << (vertex & 63);
    }

    fn unmark_inside(&mut self, vertex: u32) {
        let vertex = vertex as usize;
        self.inside[vertex >> 6] &= !(1u64 << (vertex & 63));
    }

    /// Row mode only: whether `vertex`, an id read from a row of the graph
    /// this scratch was sized for, is in N(v).
    #[inline]
    fn is_inside(&self, vertex: u32) -> bool {
        let vertex = vertex as usize;
        debug_assert!(vertex >> 6 < self.inside.len());
        // SAFETY: `inside` has a word for every 64 vertex ids of the graph.
        unsafe { *self.inside.get_unchecked(vertex >> 6) & (1u64 << (vertex & 63)) != 0 }
    }

    fn clear_inside(&mut self, nbrs: &[u32], bitset_words: usize) {
        if bitset_words > 0 {
            self.inside[..bitset_words].fill(0);
        } else {
            for &vertex in nbrs {
                self.unmark_inside(vertex);
            }
        }
    }

    fn prepare_inside(&mut self, graph: &EliminationGraph, v: u32, nbrs: &[u32]) {
        if graph.bitset_words > 0 {
            // In bitset mode `inside` is a copy of v's row, so it is indexed
            // by slot like the row is, and only its first `bitset_words` words
            // are in use — a bitset re-indexed over the residual is shorter
            // than one word per vertex of the graph.
            let words = graph.bitset_words;
            let start = graph.bitset_slot_of(v) * words;
            self.inside[..words].copy_from_slice(&graph.bitset[start..start + words]);
        } else {
            for &vertex in nbrs {
                self.mark_inside(vertex);
            }
        }
    }

    /// Gather everything the scores around `v`'s elimination need, from the
    /// graph as it stands before it: the outside deltas, and each
    /// neighbour's four terms. `nbrs` are `v`'s live neighbours. With `fill`
    /// false the neighbourhood is known to be a clique and only the set sizes
    /// are read. Returns false, with every scratch cleared, if `deadline`
    /// passes during the fill-edge pass; the caller still eliminates `v`.
    pub(super) fn prepare(
        &mut self,
        graph: &EliminationGraph,
        v: u32,
        nbrs: &[u32],
        fill: bool,
        deadline: Option<Instant>,
    ) -> bool {
        self.prepare_with(graph, v, nbrs, fill, UnitWeights, deadline)
    }

    /// Weighted form of [`prepare`](Self::prepare): each fill edge `(x, y)`
    /// contributes `weights[x] * weights[y]` to outside common neighbours and
    /// `inside_fill`, weights cross-edges by the opposite endpoint's weight,
    /// and accumulates each neighbour's gained partner weight.
    pub(super) fn prepare_weighted(
        &mut self,
        graph: &EliminationGraph,
        v: u32,
        nbrs: &[u32],
        fill: bool,
        weights: &[u64],
        deadline: Option<Instant>,
    ) -> bool {
        if self.gained_weight.len() < graph.len() {
            self.gained_weight.resize(graph.len(), 0);
        }
        debug_assert!(
            nbrs.iter().all(|&u| self.gained_weight[u as usize] == 0),
            "weighted neighbour terms were not cleared before prepare"
        );
        self.prepare_with(graph, v, nbrs, fill, VertexWeights(weights), deadline)
    }

    fn prepare_with<W: FillWeights>(
        &mut self,
        graph: &EliminationGraph,
        v: u32,
        nbrs: &[u32],
        fill: bool,
        weights: W,
        deadline: Option<Instant>,
    ) -> bool {
        debug_assert!(self.vertices.is_empty());
        self.prepare_inside(graph, v, nbrs);
        let done = if graph.bitset_words > 0 {
            self.prepare_bs(graph, v, nbrs, fill, weights, deadline)
        } else {
            self.prepare_marker(graph, v, nbrs, fill, weights, deadline)
        };
        self.clear_inside(nbrs, graph.bitset_words);
        if !done {
            self.clear();
            self.clear_neighbours(graph, nbrs);
        }
        done
    }

    fn prepare_bs<W: FillWeights>(
        &mut self,
        graph: &EliminationGraph,
        v: u32,
        nbrs: &[u32],
        fill: bool,
        weights: W,
        deadline: Option<Instant>,
    ) -> bool {
        let w = graph.bitset_words;
        let k = nbrs.len();
        if !fill {
            self.prepare_clique(graph, nbrs);
            return true;
        }
        let vi = graph.bitset_slot_of(v);
        // `inside` is v's row, which never carries v's own bit since the
        // graph holds no self-loop; `outside` is its complement without v.
        // Both are taken out of the scratch for the pass so the loops below
        // can hold them beside the counters.
        let mut inside = std::mem::take(&mut self.inside);
        let mut outside = std::mem::take(&mut self.outside);
        let mut x_inside = std::mem::take(&mut self.x_inside);
        let mut x_outside = std::mem::take(&mut self.x_outside);
        let mut v_words = std::mem::take(&mut self.v_words);
        let mut x_words = std::mem::take(&mut self.x_words);
        debug_assert!(
            inside[vi / 64] & (1u64 << (vi % 64)) == 0,
            "vertex {v} is its own neighbour"
        );
        v_words.clear();
        crate::meter::charge(w as u64);
        for (j, (out, &word)) in outside[..w].iter_mut().zip(&inside[..w]).enumerate() {
            *out = !word;
            if word != 0 {
                v_words.push(j as u32);
            }
        }
        outside[vi / 64] &= !(1u64 << (vi % 64));
        // The fill edges in the order the elimination would record them: by
        // neighbour, then by slot, each pair once from its smaller vertex.
        // Slots run in vertex-id order, so the slots say which is smaller.
        let mut done = true;
        let mut pacer = DeadlinePacer::new();
        'neighbours: for &u_raw in nbrs {
            let u = graph.bitset_slot_of(u_raw);
            let w_u = weights.weight(u_raw);
            crate::meter::charge(v_words.len() as u64);
            let u_word_idx = u / 64;
            let u_bit = u % 64;
            // u's fill edges are v's other neighbours that u's row lacks:
            // u's own bit leaves v's row while they are read, and is put
            // back after. u is never a common neighbour of its own fill
            // edge, so the pass over each edge does not see the difference.
            inside[u_word_idx] &= !(1u64 << u_bit);
            let u_row = &graph.bitset[u * w..u * w + w];
            let mut gained = 0u32;
            let mut masked = false;
            // u's own word may have gone empty above; walking it is harmless.
            for &j in &v_words {
                let j = j as usize;
                debug_assert!(j < w);
                // SAFETY: `v_words` holds indices below `w`, and `inside`
                // and u's row both hold `w` words.
                let (inside_word, u_word) =
                    unsafe { (*inside.get_unchecked(j), *u_row.get_unchecked(j)) };
                let mask = inside_word & !u_word;
                gained += mask.count_ones();
                // Each fill pair is processed once from its smaller slot: for
                // words strictly below `u_word_idx` every bit has `other < u`,
                // and in `u_word_idx` only bits strictly above `u_bit` qualify.
                if j < u_word_idx {
                    continue;
                }
                let mut above = if j == u_word_idx {
                    mask & !(u64::MAX >> (63 - u_bit))
                } else {
                    mask
                };
                while above != 0 {
                    let other = j * 64 + above.trailing_zeros() as usize;
                    above &= above - 1;
                    if pacer.due() && crate::deadline::expired(deadline) {
                        inside[u_word_idx] |= 1u64 << u_bit;
                        done = false;
                        break 'neighbours;
                    }
                    if !masked {
                        // u's row split by v's, once for all the fill
                        // edges read from u, keeping the words that
                        // hold a bit of either part. The words left
                        // stale are never read.
                        masked = true;
                        crate::meter::charge(w as u64);
                        x_words.clear();
                        let rows = u_row.iter().zip(&inside[..w]).zip(&outside[..w]);
                        let splits = x_inside[..w].iter_mut().zip(x_outside[..w].iter_mut());
                        for (j, (((&x_word, &in_word), &out_word), (x_in, x_out))) in
                            rows.zip(splits).enumerate()
                        {
                            let split_in = x_word & in_word;
                            let split_out = x_word & out_word;
                            if (split_in | split_out) != 0 {
                                x_words.push(j as u32);
                                *x_in = split_in;
                                *x_out = split_out;
                            }
                        }
                    }
                    let w_other = if W::UNIT {
                        1
                    } else {
                        let other_raw = graph.bitset_vertex_at(other);
                        let w_other = weights.weight(other_raw);
                        self.gained_weight[u_raw as usize] += w_other;
                        self.gained_weight[other_raw as usize] += w_u;
                        w_other
                    };
                    let split = SplitRow {
                        words: &x_words,
                        inside: &x_inside,
                        outside: &x_outside,
                    };
                    self.fill_edge_bs(graph, split, (u, w_u), (other, w_other), weights);
                }
            }
            inside[u_word_idx] |= 1u64 << u_bit;
            // The fill edges at u are B \ A. A ∩ B is the rest of B, and
            // A \ B the rest of A, whose size is u's degree less v.
            self.gained[u_raw as usize] = gained;
            self.kept[u_raw as usize] = (graph.degree(u_raw) + gained as usize - k) as u32;
        }
        self.inside = inside;
        self.outside = outside;
        self.x_inside = x_inside;
        self.x_outside = x_outside;
        self.v_words = v_words;
        self.x_words = x_words;
        done
    }

    /// One fill edge of v between the slots `x` and `y` (with weights `w_x`
    /// and `w_y`), both in N(v), with x's row already split into `split`: its
    /// common neighbours inside N(v) each lose `w_x * w_y` from A ∩ B, those
    /// outside lose `w_x * w_y` from their own fill, and the outside common
    /// neighbours' weight sum feeds `cross[x]` (scaled by `w_y`) and
    /// `cross[y]` (scaled by `w_x`).
    #[inline]
    fn fill_edge_bs<W: FillWeights>(
        &mut self,
        graph: &EliminationGraph,
        split: SplitRow<'_>,
        (x, w_x): (usize, u64),
        (y, w_y): (usize, u64),
        weights: W,
    ) {
        let w = graph.bitset_words;
        crate::meter::charge(split.words.len() as u64);
        let ys = y * w;
        let edge_w = w_x * w_y;
        let mut out = 0u64;
        debug_assert!(ys + w <= graph.bitset.len());
        // SAFETY: y is a slot read from the bitset's own rows, and the
        // bitset holds `w` words for every slot.
        let y_row = unsafe { graph.bitset.get_unchecked(ys..ys + w) };
        for &word in split.words {
            let word = word as usize;
            debug_assert!(word < w && word < split.inside.len() && word < split.outside.len());
            // SAFETY: `split.words` holds indices below `w`, and y's row and
            // both halves of the split hold `w` words.
            let (y_word, x_in, x_out) = unsafe {
                (
                    *y_row.get_unchecked(word),
                    *split.inside.get_unchecked(word),
                    *split.outside.get_unchecked(word),
                )
            };
            let mut ins = y_word & x_in;
            while ins != 0 {
                let slot = word * 64 + ins.trailing_zeros() as usize;
                // SAFETY: a set bit of a row is a slot the bitset was built
                // with, and the counters have one entry per vertex of the
                // graph, which is at least one per slot.
                unsafe { *self.inside_fill.get_unchecked_mut(slot) += edge_w };
                ins &= ins - 1;
            }
            let mut outs = y_word & x_out;
            while outs != 0 {
                let slot = word * 64 + outs.trailing_zeros() as usize;
                self.add_delta(slot as u32, edge_w);
                out += if W::UNIT {
                    1
                } else {
                    weights.weight(graph.bitset_vertex_at(slot))
                };
                outs &= outs - 1;
            }
        }
        self.cross[x] += w_y * out;
        self.cross[y] += w_x * out;
    }

    fn prepare_marker<W: FillWeights>(
        &mut self,
        graph: &EliminationGraph,
        v: u32,
        nbrs: &[u32],
        fill: bool,
        weights: W,
        deadline: Option<Instant>,
    ) -> bool {
        let k = nbrs.len();
        if !fill {
            self.prepare_clique(graph, nbrs);
            return true;
        }
        let mut pacer = DeadlinePacer::new();
        self.partners.clear();
        self.starts.clear();
        self.v_position.clear();
        let ahead_of_walk = prefetching(self.marker.len());
        for &u in nbrs {
            // Stamp u's row: it says which of v's other neighbours u lacks,
            // which are its fill edges, and stays valid while they are
            // processed since nothing below stamps again. The same walk
            // finds v, which the elimination takes out of the row.
            self.bump_stamp();
            let stamp = self.stamp;
            let row = &graph.adj[u as usize];
            crate::meter::charge((row.len() + k) as u64);
            let mut v_position = 0usize;
            for (position, &z) in row.iter().enumerate() {
                if ahead_of_walk && let Some(&ahead) = row.get(position + PREFETCH_DISTANCE) {
                    prefetch(&self.marker, ahead as usize);
                }
                debug_assert!((z as usize) < self.marker.len());
                // SAFETY: a row holds vertex ids of the graph this scratch was
                // sized for, and `marker` has an entry per vertex.
                unsafe { *self.marker.get_unchecked_mut(z as usize) = stamp };
                if z == v {
                    v_position = position;
                }
            }
            debug_assert_eq!(row[v_position], v, "row is not a neighbour of {v}");
            self.v_position.push(v_position as u32);
            let start = self.partners.len();
            self.starts.push(start as u32);
            // The fill edges in the order the elimination would record them:
            // by neighbour, then by the neighbour list, each pair once from
            // its smaller vertex.
            let mut gained_w = 0u64;
            for &y in nbrs {
                if y != u && self.marker[y as usize] != stamp {
                    self.partners.push(y);
                    if !W::UNIT {
                        gained_w += weights.weight(y);
                    }
                    if u < y {
                        if pacer.due() && crate::deadline::expired(deadline) {
                            return false;
                        }
                        self.fill_edge_marker(graph, v, u, y, stamp, weights);
                    }
                }
            }
            // As in the bitset pass: the fill edges at u are B \ A, and A \ B
            // is the rest of u's row less v.
            let gained = self.partners.len() - start;
            self.gained[u as usize] = gained as u32;
            self.kept[u as usize] = (row.len() + gained - k) as u32;
            if !W::UNIT {
                self.gained_weight[u as usize] = gained_w;
            }
        }
        self.starts.push(self.partners.len() as u32);
        true
    }

    /// The sparse form of [`fill_edge_bs`](Self::fill_edge_bs), with x's row
    /// stamped. y's row is walked as the elimination would leave it, with the
    /// last entry moved into v's place, so the outside vertices are first
    /// touched in the order they always were.
    #[inline]
    fn fill_edge_marker<W: FillWeights>(
        &mut self,
        graph: &EliminationGraph,
        v: u32,
        x: u32,
        y: u32,
        stamp: u16,
        weights: W,
    ) {
        let row = &graph.adj[y as usize];
        crate::meter::charge(row.len() as u64);
        let last = row.len() - 1;
        let w_x = weights.weight(x);
        let w_y = weights.weight(y);
        let edge_w = w_x * w_y;
        let mut out = 0u64;
        let ahead_of_walk = prefetching(self.marker.len());
        for (position, &entry) in row[..last].iter().enumerate() {
            if ahead_of_walk && let Some(&ahead) = row.get(position + PREFETCH_DISTANCE) {
                prefetch(&self.marker, ahead as usize);
            }
            let z = if entry == v { row[last] } else { entry };
            debug_assert!((z as usize) < self.marker.len());
            // SAFETY: as in `prepare_marker`, a row entry is a vertex id and
            // the scratch has an entry per vertex.
            if unsafe { *self.marker.get_unchecked(z as usize) } != stamp {
                continue;
            }
            if self.is_inside(z) {
                self.inside_fill[z as usize] += edge_w;
            } else {
                self.add_delta(z, edge_w);
                out += weights.weight(z);
            }
        }
        self.cross[x as usize] += w_y * out;
        self.cross[y as usize] += w_x * out;
    }

    /// The next vertex outside N(v) whose fill changed, and by how much, in
    /// reverse first-touch order.
    pub(super) fn pop_delta(&mut self, graph: &EliminationGraph) -> Option<(u32, u64)> {
        self.vertices.pop().map(|index| {
            let delta = std::mem::replace(&mut self.delta[index as usize], 0);
            let vertex = if graph.bitset_words > 0 {
                graph.bitset_vertex_at(index as usize)
            } else {
                index
            };
            (vertex, delta)
        })
    }

    /// The fill of `u`, a neighbour of the vertex [`prepare`](Self::prepare)
    /// was given, after that elimination, from its fill `old` before it.
    /// Consumes u's terms.
    #[inline]
    pub(super) fn neighbour_fill(&mut self, graph: &EliminationGraph, u: u32, old: u64) -> u64 {
        let index = Self::bit_index(graph, u);
        let inside_fill = std::mem::take(&mut self.inside_fill[index]);
        let cross = std::mem::take(&mut self.cross[index]);
        let u = u as usize;
        let kept = u64::from(std::mem::take(&mut self.kept[u]));
        let gained = u64::from(std::mem::take(&mut self.gained[u]));
        let added = kept * gained;
        let removed = inside_fill + cross + kept;
        debug_assert!(old + added >= removed, "fill of {u} would go negative");
        old + added - removed
    }

    /// Weighted form of [`neighbour_fill`](Self::neighbour_fill): returns
    /// `(new_weighted_fill, gained_weight)` for neighbour `u`, consuming `u`'s
    /// terms. `u_nbr_weight` is the sum of `u`'s live neighbour weights before
    /// the elimination.
    #[inline]
    pub(super) fn weighted_neighbour_fill(
        &mut self,
        graph: &EliminationGraph,
        u: u32,
        old: u64,
        w_u: u64,
        u_nbr_weight: u64,
        elim: WeightedElim,
    ) -> (u64, u64) {
        let index = Self::bit_index(graph, u);
        let inside_fill = std::mem::take(&mut self.inside_fill[index]);
        let cross = std::mem::take(&mut self.cross[index]);
        let u = u as usize;
        let gained_w = std::mem::take(&mut self.gained_weight[u]);
        self.kept[u] = 0;
        self.gained[u] = 0;
        debug_assert!(
            u_nbr_weight + w_u + gained_w >= elim.v_nbr_weight + elim.v_weight,
            "kept neighbour weight of {u} would go negative"
        );
        let kept_w = u_nbr_weight + w_u + gained_w - elim.v_nbr_weight - elim.v_weight;
        let added = kept_w * gained_w;
        let removed = inside_fill + cross + elim.v_weight * kept_w;
        debug_assert!(
            old + added >= removed,
            "weighted fill of {u} would go negative"
        );
        (old + added - removed, gained_w)
    }
}
