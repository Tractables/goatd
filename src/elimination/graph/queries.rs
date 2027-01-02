//! Neighbourhood clique, almost-simplicial, set-difference, and bitset
//! fill-count queries over an [`EliminationGraph`].

use super::EliminationGraph;
use super::bitset::{difference_popcount_by, intersection_popcount_by};

impl EliminationGraph {
    /// O(1) check: is the active residual a complete graph?
    pub(in crate::elimination) fn is_residual_clique(&self) -> bool {
        let n = self.num_active;
        let complete_edges = (n as u64) * (n.saturating_sub(1) as u64) / 2;
        n < 2 || self.num_edges as u64 == complete_edges
    }

    /// Is the live neighbourhood of `v` a clique?
    ///
    /// Takes `&mut self` for the stamp marker the sparse path answers from;
    /// the graph itself is unchanged.
    #[allow(clippy::wrong_self_convention)]
    pub(in crate::elimination) fn is_simplicial(&mut self, v: u32) -> bool {
        if self.bitset_words > 0 {
            let vbs = self.bitset_row_of(v);
            let mut words_scanned = 0u64;
            for (j, &word_bits) in vbs.iter().enumerate() {
                let mut word = word_bits;
                while word != 0 {
                    let lsb = word.trailing_zeros() as usize;
                    let u = j * 64 + lsb;
                    let ubs = self.bitset_row_at_slot(u);
                    // v is not simplicial iff some other neighbour w2 of v is
                    // not a neighbour of u, i.e. N(v) & ~N(u) has a bit set
                    // besides u's own.
                    for (l, &v_word) in vbs.iter().enumerate() {
                        words_scanned += 1;
                        let non_nbrs = v_word & !ubs[l];
                        let masked = if l == u / 64 {
                            non_nbrs & !(1u64 << (u % 64))
                        } else {
                            non_nbrs
                        };
                        if masked != 0 {
                            crate::meter::charge(words_scanned);
                            return false;
                        }
                    }
                    word &= word - 1;
                }
            }
            crate::meter::charge(words_scanned);
            true
        } else {
            self.simplicial_by_rows(v)
        }
    }

    /// [`is_simplicial`](Self::is_simplicial) against the adjacency rows.
    ///
    /// The pairs are the pairs of the nested scan, in the same order, so the
    /// same missing edge is the one that ends the walk. What differs is how
    /// each pair is answered: an indexed row is probed, and an unindexed one
    /// is stamped once and its `k - i - 1` remaining questions answered from
    /// the marker, rather than scanned again per pair. Each pair still costs
    /// what the same test costs [`contains_edge`](Self::contains_edge), so
    /// what a caller spends does not depend on which way it was answered.
    fn simplicial_by_rows(&mut self, v: u32) -> bool {
        let k = self.adj[v as usize].len();
        // The last neighbour has no pair of its own: every pair it is in has
        // already been tested from the other end.
        for i in 0..k.saturating_sub(1) {
            let u = self.adj[v as usize][i] as usize;
            let units = self.row_lookup_units(u as u32);
            let stamp = self.stamp_if_unindexed(u);
            let neighbours = &self.adj[v as usize];
            for &w in &neighbours[i + 1..] {
                crate::meter::charge(units);
                let present = match stamp {
                    Some(stamp) => self.marker_has_stamp(w, stamp),
                    None => self.row_contains(u as u32, w),
                };
                if !present {
                    return false;
                }
            }
        }
        true
    }

    /// The one edge missing from `v`'s neighbourhood, if exactly one is.
    ///
    /// `None` when the neighbourhood is already a clique and when two or more
    /// edges are missing, which is what the almost-simplicial rule needs: it
    /// fires only on the single-missing-edge case, and the pair is then unique.
    ///
    /// The bitset path counts, for each u ∈ N(v), how many of v's other
    /// neighbours u is not adjacent to. The sum over N(v) counts every missing
    /// edge twice, so the scan can stop as soon as it passes two, and the two
    /// vertices contributing one each are the endpoints. That is O(k · words)
    /// against the O(k²) membership tests of the pairwise scan, and on a
    /// residual of a few thousand vertices with degrees in the thousands the
    /// difference is seconds.
    pub(in crate::elimination) fn almost_simplicial_nonedge(&self, v: u32) -> Option<(u32, u32)> {
        if self.bitset_words == 0 {
            let neighbours = &self.adj[v as usize];
            let mut missing: Option<(u32, u32)> = None;
            for i in 0..neighbours.len() {
                for j in (i + 1)..neighbours.len() {
                    if !self.contains_edge(neighbours[i], neighbours[j]) {
                        if missing.is_some() {
                            return None;
                        }
                        missing = Some((neighbours[i], neighbours[j]));
                    }
                }
            }
            return missing;
        }

        let vbs = self.bitset_row_of(v);
        let w = vbs.len();
        let mut endpoints: [u32; 2] = [0, 0];
        let mut found = 0usize;
        let mut total = 0u64;
        let mut neighbours_scanned = 0u64;
        for (j, &word_bits) in vbs.iter().enumerate() {
            let mut bits = word_bits;
            while bits != 0 {
                let u = self.vertex_at(j * 64 + bits.trailing_zeros() as usize);
                bits &= bits - 1;
                neighbours_scanned += 1;
                // u itself is in N(v) and not in N(u), so one of the counted
                // bits is always u.
                let missing_at_u = self.bitset_difference_count(v, u) - 1;
                total += missing_at_u;
                if total > 2 {
                    crate::meter::charge(neighbours_scanned * w as u64);
                    return None;
                }
                if missing_at_u == 1 {
                    // `found` only rises together with `total`, so a third
                    // neighbour missing one would need `total == 3`, and the
                    // check above has already returned on that.
                    debug_assert!(found < 2, "a third almost-simplicial endpoint");
                    endpoints[found] = u;
                    found += 1;
                }
            }
        }
        crate::meter::charge(neighbours_scanned * w as u64);
        if total == 2 && found == 2 {
            Some((endpoints[0], endpoints[1]))
        } else {
            None
        }
    }

    pub(in crate::elimination) fn bitset_difference_count(&self, left: u32, right: u32) -> u64 {
        #[cfg(target_arch = "x86_64")]
        if self.has_hardware_popcount() {
            // SAFETY: the flag is set only after runtime feature detection.
            return unsafe { self.bitset_difference_count_popcnt(left, right) };
        }
        self.bitset_difference_count_by(left, right, |word| word.count_ones() as u64)
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "popcnt")]
    unsafe fn bitset_difference_count_popcnt(&self, left: u32, right: u32) -> u64 {
        self.bitset_difference_count_by(left, right, |word| {
            std::arch::x86_64::_popcnt64(word as i64) as u64
        })
    }

    #[inline(always)]
    fn bitset_difference_count_by(
        &self,
        left: u32,
        right: u32,
        popcount: impl Fn(u64) -> u64 + Copy,
    ) -> u64 {
        difference_popcount_by(
            self.bitset_row_of(left),
            self.bitset_row_of(right),
            popcount,
        )
    }

    /// Fill count of `v` via bitset intersection: for each u ∈ N(v),
    /// popcount(bitset[u] & bitset[v]) counts N(v) members adjacent to u;
    /// summed and halved gives edges within N(v). O(k · words) vs
    /// O(k · avg_deg) for the marker path.
    pub(in crate::elimination) fn fill_count_of_bs(&self, v: u32) -> u64 {
        #[cfg(target_arch = "x86_64")]
        if self.has_hardware_popcount() {
            // SAFETY: the flag is set only after runtime feature detection.
            return unsafe { self.fill_count_of_bs_popcnt(v) };
        }
        self.fill_count_of_bs_by(v, |word| word.count_ones() as u64)
    }

    #[cfg(test)]
    pub(in crate::elimination) fn fill_count_of_bs_portable(&self, v: u32) -> u64 {
        self.fill_count_of_bs_by(v, |word| word.count_ones() as u64)
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "popcnt")]
    unsafe fn fill_count_of_bs_popcnt(&self, v: u32) -> u64 {
        self.fill_count_of_bs_by(v, |word| std::arch::x86_64::_popcnt64(word as i64) as u64)
    }

    #[inline(always)]
    fn fill_count_of_bs_by(&self, v: u32, popcount: impl Fn(u64) -> u64 + Copy) -> u64 {
        let (vbs, k) = self.bitset_row_and_degree(v);
        let w = vbs.len();
        if k < 2 {
            return 0;
        }
        let total_pairs = k * (k - 1) / 2;

        // Hardware popcount makes dense scans win sooner. Keep the portable
        // path's earlier break-even for targets where each word costs more.
        let sparse_threshold = if self.has_hardware_popcount() {
            w
        } else {
            2 * w
        };
        let klen = k as usize;
        if k < sparse_threshold as u64 && klen <= 256 {
            return self.fill_count_of_bs_sparse(vbs, klen, total_pairs);
        }

        // Dense fallback: O(k · w).
        let mut edges = 0u64;
        for (j, &word_bits) in vbs.iter().enumerate() {
            let mut word = word_bits;
            while word != 0 {
                let lsb = word.trailing_zeros() as usize;
                let u = j * 64 + lsb;
                let ubs = self.bitset_row_at_slot(u);
                word &= word - 1;
                edges += popcount(ubs[j] & word);
                edges += intersection_popcount_by(&ubs[j + 1..], &vbs[j + 1..], popcount);
            }
        }
        total_pairs - edges
    }

    #[inline(never)]
    fn fill_count_of_bs_sparse(&self, vbs: &[u64], klen: usize, total_pairs: u64) -> u64 {
        let mut nbrs = [0u32; 256];
        let mut idx = 0;
        for (j, &v_word) in vbs.iter().enumerate() {
            let mut word = v_word;
            while word != 0 {
                let lsb = word.trailing_zeros() as usize;
                nbrs[idx] = (j * 64 + lsb) as u32;
                idx += 1;
                word &= word - 1;
            }
        }
        let mut edges = 0u64;
        for i in 0..klen {
            let u_row = self.bitset_row_at_slot(nbrs[i] as usize);
            for &other in &nbrs[i + 1..klen] {
                let x = other as usize;
                let bit = (u_row[x >> 6] >> (x & 63)) & 1;
                edges += bit;
            }
        }
        total_pairs - edges
    }
}
