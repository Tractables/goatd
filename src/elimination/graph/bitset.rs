//! Dense and compact-residual bitset promotion, bitset-mode mutations, and
//! chunked/hardware popcount kernels for [`EliminationGraph`].

use super::{EliminationGraph, PreparedFill};

/// Maximum graph size for which bitset adjacency is indexed by vertex id.
/// At n = 16384: 16384 * 256 words * 8 bytes = 32 MB per graph.
const BITSET_THRESH: usize = 16384;

/// Slot value for a vertex the bitset does not cover.
const NO_SLOT: u32 = u32::MAX;

/// Whether a graph of `n` vertices and `num_edges` edges is kept as a flat
/// bitset indexed by vertex id: small enough for the bitset to fit and dense
/// enough for it to win.
pub(super) fn bitset_mode(n: usize, num_edges: usize) -> bool {
    n <= BITSET_THRESH && num_edges.saturating_mul(128) > n.saturating_mul(n)
}

/// Whether a residual of `num_active` vertices and `num_edges` edges gets a
/// bitset re-indexed over its active vertices.
///
/// The condition is the same break-even as everywhere else — a row of bits
/// costs `num_active / 64` words against the marker path's average degree of
/// `2·num_edges / num_active`, so bits win once
/// `128·num_edges > num_active²` — and it is also the size bound. Rearranged,
/// it says the bitset's `num_active² / 8` bytes are at most `16·num_edges`,
/// twice what the adjacency rows already hold at `8·num_edges`, and the build
/// releases those rows and their membership maps. So the residual's density
/// caps the bitset against memory the graph is already holding, and there is
/// no vertex count to pick: a residual dense enough to be worth covering is
/// one whose rows already cost half of what covering it costs.
fn residual_bitset_mode(num_active: usize, num_edges: usize) -> bool {
    (num_edges as u128) * 128 > (num_active as u128) * (num_active as u128)
}

/// Two distinct rows of `w` words each, starting at `a` and `b`, borrowed
/// together so a pass over both carries no bounds check per word.
#[inline(always)]
fn rows_mut(bitset: &mut [u64], a: usize, b: usize, w: usize) -> (&mut [u64], &mut [u64]) {
    debug_assert!(a != b);
    if a < b {
        let (low, high) = bitset.split_at_mut(b);
        (&mut low[a..a + w], &mut high[..w])
    } else {
        let (low, high) = bitset.split_at_mut(a);
        (&mut high[..w], &mut low[b..b + w])
    }
}

pub(super) fn hardware_popcount_available() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("popcnt")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

#[cfg(test)]
pub(in crate::elimination) fn intersection_popcount(left: &[u64], right: &[u64]) -> u64 {
    #[cfg(target_arch = "x86_64")]
    if hardware_popcount_available() {
        // SAFETY: the runtime check above establishes the target feature.
        return unsafe { intersection_popcount_popcnt(left, right) };
    }
    intersection_popcount_by(left, right, |word| word.count_ones() as u64)
}

#[cfg(all(test, target_arch = "x86_64"))]
#[target_feature(enable = "popcnt")]
unsafe fn intersection_popcount_popcnt(left: &[u64], right: &[u64]) -> u64 {
    intersection_popcount_by(left, right, |word| {
        std::arch::x86_64::_popcnt64(word as i64) as u64
    })
}

#[inline(always)]
pub(super) fn intersection_popcount_by(
    left: &[u64],
    right: &[u64],
    popcount: impl Fn(u64) -> u64 + Copy,
) -> u64 {
    combine_popcount_by(left, right, |l, r| l & r, popcount)
}

#[inline(always)]
pub(super) fn difference_popcount_by(
    left: &[u64],
    right: &[u64],
    popcount: impl Fn(u64) -> u64 + Copy,
) -> u64 {
    combine_popcount_by(left, right, |l, r| l & !r, popcount)
}

#[inline(always)]
fn combine_popcount_by(
    left: &[u64],
    right: &[u64],
    combine: impl Fn(u64, u64) -> u64 + Copy,
    popcount: impl Fn(u64) -> u64 + Copy,
) -> u64 {
    debug_assert_eq!(left.len(), right.len());

    let mut count_0 = 0u64;
    let mut count_1 = 0u64;
    let mut count_2 = 0u64;
    let mut count_3 = 0u64;
    let (left_chunks, left_tail) = left.as_chunks::<4>();
    let (right_chunks, right_tail) = right.as_chunks::<4>();
    for (left, right) in left_chunks.iter().zip(right_chunks) {
        count_0 += popcount(combine(left[0], right[0]));
        count_1 += popcount(combine(left[1], right[1]));
        count_2 += popcount(combine(left[2], right[2]));
        count_3 += popcount(combine(left[3], right[3]));
    }
    let tail = left_tail
        .iter()
        .zip(right_tail)
        .map(|(&left, &right)| popcount(combine(left, right)))
        .sum::<u64>();

    count_0 + count_1 + count_2 + count_3 + tail
}

impl EliminationGraph {
    /// The slot holding `v`. Only valid in bitset mode, and only for a vertex
    /// the bitset covers — every vertex that was active when it was built.
    #[inline]
    fn slot(&self, v: u32) -> usize {
        if !self.bitset_compact {
            return v as usize;
        }
        let slot = self.bitset_slot[v as usize];
        debug_assert_ne!(slot, NO_SLOT, "vertex {v} is outside the bitset");
        slot as usize
    }

    /// The vertex in `slot`.
    #[inline]
    pub(super) fn vertex_at(&self, slot: usize) -> u32 {
        if !self.bitset_compact {
            return slot as u32;
        }
        self.slot_vertex[slot]
    }

    /// The slot holding `v`, for the callers outside this module that read
    /// `bitset` directly.
    #[inline]
    pub(in crate::elimination) fn bitset_slot_of(&self, v: u32) -> usize {
        self.slot(v)
    }

    /// The vertex in `slot`, for those same callers.
    #[inline]
    pub(in crate::elimination) fn bitset_vertex_at(&self, slot: usize) -> u32 {
        self.vertex_at(slot)
    }

    #[inline]
    pub(super) fn has_hardware_popcount(&self) -> bool {
        self.hardware_popcount
    }

    #[inline]
    pub(super) fn bitset_degree_of(&self, v: u32) -> usize {
        self.bitset_degree[self.slot(v)] as usize
    }

    #[inline]
    pub(super) fn bitset_row_at_slot(&self, slot: usize) -> &[u64] {
        let w = self.bitset_words;
        &self.bitset[slot * w..slot * w + w]
    }

    #[inline]
    pub(super) fn bitset_row_of(&self, v: u32) -> &[u64] {
        self.bitset_row_at_slot(self.slot(v))
    }

    #[inline]
    pub(super) fn bitset_row_and_degree(&self, v: u32) -> (&[u64], u64) {
        let vi = self.slot(v);
        let w = self.bitset_words;
        (
            &self.bitset[vi * w..vi * w + w],
            self.bitset_degree[vi] as u64,
        )
    }

    #[inline]
    pub(super) fn contains_edge_bs(&self, u: u32, v: u32) -> bool {
        let w = self.bitset_words;
        let vi = self.slot(v);
        self.bitset[self.slot(u) * w + vi / 64] & (1u64 << (vi % 64)) != 0
    }

    pub(super) fn collect_live_nbrs_bs(&self, v: u32, buf: &mut Vec<u32>) {
        let w = self.bitset_words;
        let vb = self.slot(v) * w;
        for j in 0..w {
            let mut bits = self.bitset[vb + j];
            while bits != 0 {
                let lsb = bits.trailing_zeros() as usize;
                buf.push(self.vertex_at(j * 64 + lsb));
                bits &= bits - 1;
            }
        }
    }

    /// Raw buffer pointers and capacities for the bitset arrays, used to verify
    /// in-place reuse across mid-elimination promotions on a recycled graph.
    #[cfg(test)]
    pub(in crate::elimination) fn bitset_buffers(&self) -> [(*const u8, usize); 4] {
        [
            (self.bitset.as_ptr().cast(), self.bitset.capacity()),
            (
                self.bitset_degree.as_ptr().cast(),
                self.bitset_degree.capacity(),
            ),
            (
                self.bitset_slot.as_ptr().cast(),
                self.bitset_slot.capacity(),
            ),
            (
                self.slot_vertex.as_ptr().cast(),
                self.slot_vertex.capacity(),
            ),
        ]
    }

    /// True when promoting from adj-only to bitset-assisted representation is
    /// worthwhile.
    ///
    /// A graph small enough to index by vertex id promotes on density alone:
    /// the bitset's O(k · words) beats the marker path's O(k · avg_deg) once
    /// `128·num_edges > n · num_active` — `num_active`, not `n`, so promotion
    /// still fires when fill edges densify the graph mid-elimination even
    /// though `from_edges` saw it as sparse.
    ///
    /// A larger graph promotes on its residual instead: once elimination has
    /// left a dense core, a bitset over the active vertices is the residual's
    /// size and not the graph's. This is where an elimination on a dense core
    /// costs its degree squared membership tests against the rows, and a row
    /// of bits turns that into degree times words. See
    /// [`residual_bitset_mode`] for why the density condition is also the size
    /// bound.
    pub(in crate::elimination) fn should_promote_bitset(&self) -> bool {
        if self.bitset_words > 0 {
            return false;
        }
        let n = self.adj.len();
        if n == 0 {
            return false;
        }
        if n <= BITSET_THRESH {
            return self.num_edges.saturating_mul(128) > n.saturating_mul(self.num_active.max(1));
        }
        residual_bitset_mode(self.num_active, self.num_edges)
    }

    /// Allocate and populate the bitset adjacency from `adj`, switching the
    /// graph into bitset mode. After this, `adj` is no longer maintained, so
    /// a caller that reads `graph.adj` directly must not call this mid-loop.
    ///
    /// A graph of at most [`BITSET_THRESH`] vertices is indexed by vertex id;
    /// a larger one is indexed over its active vertices. Either way the rows
    /// are released, since they are neither read nor maintained afterwards.
    pub(in crate::elimination) fn promote_bitset(&mut self) {
        debug_assert_eq!(self.bitset_words, 0);
        let n = self.adj.len();
        if n == 0 {
            return;
        }
        self.build_bitset(n > BITSET_THRESH);
    }

    /// Build the bitset from the adjacency rows and release them. `compact`
    /// indexes it over the active vertices; otherwise slots are vertex ids.
    /// Reuses existing bitset buffer capacities when promoting a recycled
    /// working graph mid-elimination.
    pub(super) fn build_bitset(&mut self, compact: bool) {
        let n = self.adj.len();
        let slots = if compact {
            self.bitset_slot.clear();
            self.bitset_slot.resize(n, NO_SLOT);
            self.slot_vertex.clear();
            self.slot_vertex.reserve(self.num_active);
            for (v, &active) in self.active.iter().enumerate() {
                if active {
                    self.bitset_slot[v] = self.slot_vertex.len() as u32;
                    self.slot_vertex.push(v as u32);
                }
            }
            self.slot_vertex.len()
        } else {
            self.bitset_slot.clear();
            self.slot_vertex.clear();
            n
        };
        self.bitset_compact = compact;
        let w = slots.div_ceil(64);
        self.bitset.clear();
        self.bitset.resize(slots * w, 0);
        self.bitset_degree.clear();
        self.bitset_degree.resize(slots, 0);
        let Self {
            adj,
            active,
            bitset,
            bitset_degree,
            bitset_slot,
            ..
        } = self;
        for v in 0..n {
            if !active[v] {
                if !compact {
                    // An inactive vertex keeps the degree its row still reports, as
                    // the vertex-indexed build always has.
                    bitset_degree[v] = adj[v].len() as u32;
                }
                continue;
            }
            let vs = if compact { bitset_slot[v] as usize } else { v };
            bitset_degree[vs] = adj[v].len() as u32;
            let vb = vs * w;
            for &u in &adj[v] {
                let us = if compact {
                    bitset_slot[u as usize] as usize
                } else {
                    u as usize
                };
                bitset[vb + us / 64] |= 1u64 << (us % 64);
            }
        }
        // Every path that reads a row is guarded by `bitset_words == 0`, so
        // from here the rows are memory holding an answer nobody asks for.
        for row in self.adj.iter_mut() {
            if row.capacity() != 0 {
                *row = Vec::new();
            }
        }
        self.bitset_words = w;
        self.drop_row_indexes();
    }

    /// Add edge (u, v) using the bitset for O(1) existence check. Assumes
    /// `bitset_words > 0`.
    pub(super) fn add_edge_bs(&mut self, u: u32, v: u32) -> bool {
        if u == v {
            return false;
        }
        let ui = self.slot(u);
        let vi = self.slot(v);
        let w = self.bitset_words;
        let word_u = ui / 64;
        let bit_u = 1u64 << (ui % 64);
        if self.bitset[vi * w + word_u] & bit_u != 0 {
            return false;
        }
        self.bitset[vi * w + word_u] |= bit_u;
        self.bitset[ui * w + vi / 64] |= 1u64 << (vi % 64);
        self.bitset_degree[ui] += 1;
        self.bitset_degree[vi] += 1;
        self.num_edges += 1;
        true
    }

    pub(super) fn eliminate_with_nbrs_bs(&mut self, v: u32, neighbours: &[u32]) {
        #[cfg(target_arch = "x86_64")]
        if self.hardware_popcount {
            // SAFETY: the flag is set only after runtime feature detection.
            return unsafe { self.eliminate_with_nbrs_bs_popcnt(v, neighbours) };
        }
        self.eliminate_with_nbrs_bs_by(v, neighbours, |word| word.count_ones());
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "popcnt")]
    unsafe fn eliminate_with_nbrs_bs_popcnt(&mut self, v: u32, neighbours: &[u32]) {
        self.eliminate_with_nbrs_bs_by(v, neighbours, |word| {
            std::arch::x86_64::_popcnt64(word as i64) as u32
        });
    }

    #[inline(always)]
    fn eliminate_with_nbrs_bs_by(
        &mut self,
        v: u32,
        neighbours: &[u32],
        popcount: impl Fn(u64) -> u32 + Copy,
    ) {
        let vi = self.slot(v);
        let w = self.bitset_words;
        let vb = vi * w;
        let mut pushes: usize = 0;

        let v_word = vi / 64;
        let v_bit = 1u64 << (vi % 64);
        debug_assert!(
            self.bitset[vb + v_word] & v_bit == 0,
            "vertex {v} is its own neighbour"
        );

        for &u_raw in neighbours {
            let u = self.slot(u_raw);
            let ub = u * w;
            let u_word = u / 64;
            let u_bit = 1u64 << (u % 64);
            debug_assert!(
                self.bitset[vb + u_word] & u_bit != 0,
                "eliminating {v} with a vertex that is not its neighbour"
            );
            // Take u out of v's row for the scan below, rather than masking
            // its bit off once per word, and put it back before the next
            // neighbour reads the row. v's own bit needs no such care: the
            // graph holds no self-loop, so v's row never carries it.
            self.bitset[vb + u_word] &= !u_bit;
            // The symmetric fill edge (bitset[wj] gaining bit u) is set when
            // wj's own outer-loop iteration runs, not here — bitset[wj] still
            // lacks bit u at that point, so u still shows up in wj's mask.
            let (v_row, u_row) = rows_mut(&mut self.bitset, vb, ub, w);
            let mut added = 0u32;
            for (&v_word, u_word) in v_row.iter().zip(u_row.iter_mut()) {
                let fill_mask = v_word & !*u_word;
                *u_word |= fill_mask;
                added += popcount(fill_mask);
            }
            self.bitset_degree[u] += added;
            pushes += added as usize;
            self.bitset[vb + u_word] |= u_bit;
            self.bitset[ub + v_word] &= !v_bit;
            self.bitset_degree[u] -= 1;
        }

        self.bitset[vb..vb + w].fill(0);
        self.bitset_degree[vi] = 0;
        self.finish_elimination(v, neighbours.len(), pushes);
    }

    pub(super) fn eliminate_prepared_bs(
        &mut self,
        v: u32,
        neighbours: &[u32],
        fill: &PreparedFill<'_>,
    ) {
        let k = neighbours.len();
        let w = self.bitset_words;
        let vi = self.slot(v);
        let vb = vi * w;
        let v_word = vi / 64;
        let v_bit = 1u64 << (vi % 64);
        let mut filled = 0u64;
        let mut pushes = 0usize;
        for &u_raw in neighbours {
            let u = self.slot(u_raw);
            let ub = u * w;
            let gained = fill.gained[u_raw as usize];
            if gained > 0 {
                // As in the unprepared pass: u's bit leaves v's row while
                // u's row takes what it lacks of it.
                filled += 1;
                let u_word = u / 64;
                let u_bit = 1u64 << (u % 64);
                self.bitset[vb + u_word] &= !u_bit;
                let (v_row, u_row) = rows_mut(&mut self.bitset, vb, ub, w);
                debug_assert_eq!(
                    v_row
                        .iter()
                        .zip(u_row.iter())
                        .map(|(&a, &b)| (a & !b).count_ones())
                        .sum::<u32>(),
                    gained,
                    "prepared fill count of {u_raw} disagrees with the rows"
                );
                for (&from_v, into_u) in v_row.iter().zip(u_row.iter_mut()) {
                    *into_u |= from_v;
                }
                self.bitset[vb + u_word] |= u_bit;
                self.bitset_degree[u] += gained;
                pushes += gained as usize;
            }
            self.bitset[ub + v_word] &= !v_bit;
            self.bitset_degree[u] -= 1;
        }
        self.bitset[vb..vb + w].fill(0);
        self.bitset_degree[vi] = 0;
        crate::meter::charge((k as u64).saturating_add(filled.saturating_mul(w as u64)));
        self.finish_elimination(v, k, pushes);
    }

    pub(super) fn remove_without_fill_nbrs_bs(&mut self, v: u32, nbrs: &[u32]) {
        let w = self.bitset_words;
        let vs = self.slot(v);
        for &u in nbrs {
            let us = self.slot(u);
            self.bitset[us * w + vs / 64] &= !(1u64 << (vs % 64));
            self.bitset_degree[us] -= 1;
        }
        let vb = vs * w;
        self.bitset[vb..vb + w].fill(0);
        self.bitset_degree[vs] = 0;
    }
}
