//! Mutable graph for elimination-based tree-decomposition.
//!
//! Adjacency is `Vec<Vec<u32>>` rather than `Vec<FxHashSet<u32>>`: Vec
//! iteration is more cache-friendly than hashbrown bucket scanning at the
//! degrees min-fill's hot path sees. Vertices are never
//! removed from the top-level vector; elimination marks them inactive and
//! clears their row.
//!
//! Dense, small graphs additionally maintain a flat bitset adjacency
//! alongside the Vec; most methods below have a bitset-mode and a
//! sparse-mode path.
//!
//! A row that grows past [`ROW_INDEX_THRESH`] additionally carries a map from
//! neighbour to its position in that row. Scanning such a row is what made
//! eliminating a vertex next to a hub cost the hub's degree rather than the
//! eliminated vertex's own; the map answers both "is `u` here" and "where is
//! `u`" without the scan. Short rows keep the plain Vec, which is what the
//! cache-friendliness argument above is about.

mod bitset;
mod queries;

use rustc_hash::FxHashMap;

use crate::prefetch::{prefetch, prefetching};

#[cfg(test)]
pub(super) use bitset::intersection_popcount;

/// Row length at which a membership map starts being maintained. Below it the
/// linear scan wins: a few hundred contiguous `u32`s are a handful of cache
/// lines, while the map costs a hash and a random probe per lookup.
pub(super) const ROW_INDEX_THRESH: usize = 256;

/// A row at most this many times longer than the bag being eliminated is
/// stamped and read through the marker rather than probed through its map;
/// see `eliminate_with_nbrs_marker`.
const WALK_ROW_FACTOR: usize = 8;

/// How many row entries ahead of the walk the marker slot is prefetched.
pub(super) const PREFETCH_DISTANCE: usize = 24;

/// Whether an edge list is already sorted, deduplicated and oriented `u < v`,
/// which is what [`crate::Graph::edges`] holds and what lets `from_edges` skip
/// the per-edge membership test.
fn is_canonical(edges: &[(u32, u32)]) -> bool {
    let mut previous: Option<(u32, u32)> = None;
    for &(u, v) in edges {
        if u >= v {
            return false;
        }
        if let Some(last) = previous
            && last >= (u, v)
        {
            return false;
        }
        previous = Some((u, v));
    }
    true
}

/// The next stamp for an elimination marker, wiping the marker on the wrap so
/// that a stale entry cannot pass for the new stamp.
///
/// It takes the two fields rather than the graph, since a caller may be
/// holding a row of the adjacency while it stamps.
#[inline]
pub(super) fn bump_stamp(stamp: &mut u16, marker: &mut [u16]) -> u16 {
    *stamp = stamp.wrapping_add(1);
    if *stamp == 0 {
        marker.fill(0);
        *stamp = 1;
    }
    *stamp
}

/// Whether an edge list holds each undirected edge at most once, which is the
/// contract [`EliminationGraph::from_unique_edges`] builds on. It sorts a copy
/// of the list, so it is only called from a `debug_assert!`, and only up to a
/// size where that sort is cheaper than the build it guards: the callers that
/// make the promise are exercised by small graphs in the tests, and a long list
/// would make a debug run of the nested-dissection recursion pay a sort per
/// component.
fn holds_each_edge_once(edges: &[(u32, u32)]) -> bool {
    if edges.len() > 4096 {
        return true;
    }
    let mut seen: Vec<(u32, u32)> = edges
        .iter()
        .map(|&(u, v)| if u <= v { (u, v) } else { (v, u) })
        .collect();
    seen.sort_unstable();
    seen.windows(2).all(|pair| pair[0] != pair[1])
}

/// What a fill collector learnt about `v`'s elimination from the graph before
/// it, for [`EliminationGraph::eliminate_prepared`]: how many vertices each
/// neighbour gains and, in sparse mode, which ones and where `v` sits in
/// its row.
pub(super) struct PreparedFill<'a> {
    /// |N(v) \ N[u]| for a neighbour u, by vertex id.
    pub(super) gained: &'a [u32],
    /// Sparse mode only: the i-th neighbour gains
    /// `partners[starts[i]..starts[i + 1]]`, in the order the unprepared
    /// elimination pushes them, and `v` is at `v_position[i]` in its row.
    pub(super) partners: &'a [u32],
    pub(super) starts: &'a [u32],
    pub(super) v_position: &'a [u32],
}

/// Build the membership map of one adjacency row.
fn build_row_index(row: &[u32], slot: &mut Option<Box<FxHashMap<u32, u32>>>) {
    let mut index: FxHashMap<u32, u32> = FxHashMap::default();
    index.reserve(row.len());
    for (position, &neighbour) in row.iter().enumerate() {
        index.insert(neighbour, position as u32);
    }
    *slot = Some(Box::new(index));
}

/// Mutable graph used by goatd during preprocessing, min-fill, and nested
/// dissection. Supports active/inactive vertices for constant-time elimination.
pub(super) struct EliminationGraph {
    pub(super) adj: Vec<Vec<u32>>,
    /// Position of each neighbour within `adj[v]`, for the rows long enough to
    /// be worth one. `None` for a short row, and for every row once the graph
    /// is in bitset mode, where `adj` stops being maintained.
    row_index: Vec<Option<Box<FxHashMap<u32, u32>>>>,
    pub(super) active: Vec<bool>,
    pub(super) num_active: usize,
    /// Count of undirected edges among active vertices. Enables O(1)
    /// clique-residual detection: the residual is complete iff
    /// `num_edges == num_active*(num_active-1)/2`.
    pub(super) num_edges: usize,
    /// Live degree in bitset mode. Adjacency rows stop being maintained after
    /// promotion, while this cache is updated with each bitset mutation.
    bitset_degree: Vec<u32>,
    /// Stamp-marker scratch for deduping fill-edge additions in
    /// O(Σdeg + k²) instead of O(k²·deg_avg). u16 halves memory footprint vs
    /// u32; the stamp wraps and clears the marker array when it does.
    elim_marker: Vec<u16>,
    elim_stamp: u16,
    /// Flat bitset adjacency over *slots*: the vertex in slot `i` occupies
    /// words `i * bitset_words .. (i+1) * bitset_words`, and bit `j` in that
    /// slice is set iff there is an edge to the vertex in slot `j`. Empty when
    /// bitset mode is disabled.
    pub(super) bitset: Vec<u64>,
    /// Number of u64 words per slot in `bitset`. 0 iff bitset is disabled.
    pub(super) bitset_words: usize,
    /// Slot of each vertex, or `NO_SLOT`. On a graph small enough to index
    /// by vertex id this is the identity; on a large graph whose residual got
    /// a bitset it covers the vertices that were active at promotion, which is
    /// what keeps the bitset to the residual's size and not the graph's.
    bitset_slot: Vec<u32>,
    /// The vertex each slot stands for, so a set bit can be reported as the
    /// vertex id every caller works in.
    slot_vertex: Vec<u32>,
    /// Whether slots are a re-indexing of the active vertices rather than
    /// vertex ids. False keeps the hot paths free of the extra lookup, which
    /// is what the graphs small enough to index by vertex id always did.
    bitset_compact: bool,
    hardware_popcount: bool,
}

/// Written out rather than derived so that `clone_from` refills the buffers a
/// working copy already has. The portfolio takes a copy of the preprocessed
/// residual for every candidate it runs, and on a graph with a few hundred
/// thousand vertices a fresh copy means an allocation per adjacency row.
///
/// Both halves destructure the whole struct, so a field added later does not
/// compile until it is handled in each.
impl Clone for EliminationGraph {
    fn clone(&self) -> Self {
        let Self {
            adj,
            row_index,
            active,
            num_active,
            num_edges,
            bitset_degree,
            elim_marker,
            elim_stamp,
            bitset,
            bitset_words,
            bitset_slot,
            slot_vertex,
            bitset_compact,
            hardware_popcount,
        } = self;
        Self {
            adj: adj.clone(),
            row_index: row_index.clone(),
            active: active.clone(),
            num_active: *num_active,
            num_edges: *num_edges,
            bitset_degree: bitset_degree.clone(),
            elim_marker: elim_marker.clone(),
            elim_stamp: *elim_stamp,
            bitset: bitset.clone(),
            bitset_words: *bitset_words,
            bitset_slot: bitset_slot.clone(),
            slot_vertex: slot_vertex.clone(),
            bitset_compact: *bitset_compact,
            hardware_popcount: *hardware_popcount,
        }
    }

    fn clone_from(&mut self, source: &Self) {
        let Self {
            adj,
            row_index,
            active,
            num_active,
            num_edges,
            bitset_degree,
            elim_marker,
            elim_stamp,
            bitset,
            bitset_words,
            bitset_slot,
            slot_vertex,
            bitset_compact,
            hardware_popcount,
        } = source;
        if *bitset_words > 0 {
            // In bitset mode every adjacency row is empty and every row index
            // is None, and nothing mutates them. Skip the O(n) pass when
            // `self` already has that shape; otherwise clear and resize to
            // release any retained sparse row buffers.
            if self.bitset_words == 0 || self.adj.len() != adj.len() {
                self.adj.clear();
                self.adj.resize_with(adj.len(), Vec::new);
                self.row_index.clear();
                self.row_index.resize_with(row_index.len(), || None);
            }
            debug_assert!(self.adj.iter().all(Vec::is_empty));
            debug_assert!(self.row_index.iter().all(Option::is_none));
            debug_assert!(adj.iter().all(Vec::is_empty));
            debug_assert!(row_index.iter().all(Option::is_none));
        } else {
            self.adj.clone_from(adj);
            self.row_index.clone_from(row_index);
            // `elim_marker` is stamp scratch whose invariant (every entry <=
            // `elim_stamp`) holds across runs of the same vertex count.
            if self.elim_marker.len() != elim_marker.len() {
                self.elim_marker.clone_from(elim_marker);
                self.elim_stamp = *elim_stamp;
            }
        }
        self.active.clone_from(active);
        self.num_active = *num_active;
        self.num_edges = *num_edges;
        self.bitset_degree.clone_from(bitset_degree);
        self.bitset.clone_from(bitset);
        self.bitset_words = *bitset_words;
        self.bitset_slot.clone_from(bitset_slot);
        self.slot_vertex.clone_from(slot_vertex);
        self.bitset_compact = *bitset_compact;
        self.hardware_popcount = *hardware_popcount;
    }
}

impl EliminationGraph {
    pub(super) fn new(n: usize) -> Self {
        EliminationGraph {
            adj: vec![Vec::new(); n],
            row_index: (0..n).map(|_| None).collect(),
            active: vec![true; n],
            num_active: n,
            num_edges: 0,
            bitset_degree: Vec::new(),
            elim_marker: vec![0u16; n],
            elim_stamp: 0,
            bitset: Vec::new(),
            bitset_words: 0,
            bitset_slot: Vec::new(),
            slot_vertex: Vec::new(),
            bitset_compact: false,
            hardware_popcount: bitset::hardware_popcount_available(),
        }
    }

    /// Whether `neighbour` is in `vertex`'s adjacency row. Sparse mode only.
    #[inline]
    fn row_contains(&self, vertex: u32, neighbour: u32) -> bool {
        match &self.row_index[vertex as usize] {
            Some(index) => index.contains_key(&neighbour),
            None => self.adj[vertex as usize].contains(&neighbour),
        }
    }

    /// Stamp `u`'s row into `elim_marker` if `u` is unindexed, returning the
    /// active stamp; returns `None` when `u` carries a membership map.
    fn stamp_if_unindexed(&mut self, u: usize) -> Option<u16> {
        if self.row_index[u].is_some() {
            return None;
        }
        let stamp = bump_stamp(&mut self.elim_stamp, &mut self.elim_marker);
        let marker = self.elim_marker.as_mut_slice();
        for &w in &self.adj[u] {
            marker[w as usize] = stamp;
        }
        Some(stamp)
    }

    #[inline]
    fn marker_has_stamp(&self, vertex: u32, stamp: u16) -> bool {
        self.elim_marker[vertex as usize] == stamp
    }

    /// Append `neighbour` to `vertex`'s row, keeping its map in step and
    /// building one if the row has just grown long enough to want it. Sparse
    /// mode only.
    #[inline]
    fn row_push(&mut self, vertex: u32, neighbour: u32) {
        let vertex = vertex as usize;
        let position = self.adj[vertex].len();
        self.adj[vertex].push(neighbour);
        if let Some(index) = self.row_index[vertex].as_deref_mut() {
            index.insert(neighbour, position as u32);
            return;
        }
        if position + 1 >= ROW_INDEX_THRESH {
            build_row_index(&self.adj[vertex], &mut self.row_index[vertex]);
        }
    }

    /// Remove `neighbour` from `vertex`'s row, exactly as the scan-and-
    /// `swap_remove` it replaces would, so row order does not depend on
    /// whether the row is indexed. Sparse mode only.
    #[inline]
    fn row_swap_remove(&mut self, vertex: u32, neighbour: u32) {
        let vertex = vertex as usize;
        let position = match &mut self.row_index[vertex] {
            Some(index) => match index.remove(&neighbour) {
                Some(position) => position as usize,
                None => return,
            },
            None => match self.adj[vertex].iter().position(|&w| w == neighbour) {
                Some(position) => position,
                None => return,
            },
        };
        let row = &mut self.adj[vertex];
        let last = row.len() - 1;
        let moved = row[last];
        row.swap_remove(position);
        if position != last
            && let Some(index) = &mut self.row_index[vertex]
        {
            index.insert(moved, position as u32);
        }
    }

    /// Whether `vertex`'s row currently carries a membership map.
    #[cfg(test)]
    pub(super) fn row_is_indexed(&self, vertex: u32) -> bool {
        self.row_index[vertex as usize].is_some()
    }

    /// Whether two graphs hold the same state: the same rows in the same
    /// order, the same membership maps, the same bitset and the same counts.
    ///
    /// The stamp marker is left out. It is scratch space for one call — every
    /// reader stamps before it reads — so two graphs can agree on everything a
    /// later step observes while carrying different stamps.
    #[cfg(test)]
    pub(super) fn same_state_as(&self, other: &Self) -> bool {
        self.adj == other.adj
            && self.row_index == other.row_index
            && self.active == other.active
            && self.num_active == other.num_active
            && self.num_edges == other.num_edges
            && self.bitset_degree == other.bitset_degree
            && self.bitset == other.bitset
            && self.bitset_words == other.bitset_words
            && self.bitset_slot == other.bitset_slot
            && self.slot_vertex == other.slot_vertex
            && self.bitset_compact == other.bitset_compact
    }

    /// Empty `vertex`'s row, as elimination does, and drop its map with it.
    #[inline]
    fn clear_row(&mut self, vertex: u32) {
        self.adj[vertex as usize].clear();
        self.row_index[vertex as usize] = None;
    }

    pub(super) fn from_edges(n: u32, edges: &[(u32, u32)]) -> Self {
        // A canonical list holds each undirected edge once with u < v, which
        // is the contract the unique path is built on, and the membership test
        // below would answer "no" on every edge of such a list.
        if is_canonical(edges) {
            return Self::from_unique_edges(n, edges);
        }
        let n = n as usize;
        let mut g = EliminationGraph::new(n);
        for &(u, v) in edges {
            assert!(
                (u as usize) < n && (v as usize) < n,
                "elimination edge ({u}, {v}) has an endpoint outside 0..{n}"
            );
        }
        for &(u, v) in edges {
            if u != v && !g.row_contains(u, v) {
                g.row_push(u, v);
                g.row_push(v, u);
                g.num_edges += 1;
            }
        }
        if bitset::bitset_mode(n, g.num_edges) {
            g.build_bitset(false);
        }
        g
    }

    /// Build from an edge list that holds each undirected edge once and no
    /// self-loop, in any order.
    ///
    /// [`Self::from_edges`] sends a canonical list straight here: the
    /// membership test its general path runs per edge answers "no" every time
    /// on such a list, so the two build the same graph — every edge pushed
    /// into both rows in list order, a membership map on every row that
    /// reaches [`ROW_INDEX_THRESH`], `num_edges == edges.len()`, and the same
    /// bitset decision taken from it.
    ///
    /// Sorting the list first would give the same graph only up to row order,
    /// and row order reaches the bags a later min-fill emits, so the callers
    /// that build a list vertex by vertex come here instead.
    pub(super) fn from_unique_edges(n: u32, edges: &[(u32, u32)]) -> Self {
        let n = n as usize;
        let mut g = EliminationGraph::new(n);
        for &(u, v) in edges {
            assert!(
                (u as usize) < n && (v as usize) < n,
                "elimination edge ({u}, {v}) has an endpoint outside 0..{n}"
            );
            debug_assert_ne!(u, v, "from_unique_edges was given the self-loop ({u}, {u})");
        }
        debug_assert!(holds_each_edge_once(edges), "an edge was given twice");
        // The edge count is known before a row is filled, so whether the graph
        // goes to bitset mode is too, and the row maps that mode drops are not
        // built in the first place.
        g.fill_rows(edges, !bitset::bitset_mode(n, edges.len()));
        if bitset::bitset_mode(n, g.num_edges) {
            g.build_bitset(false);
        }
        g
    }

    /// Fill the adjacency rows from an edge list that holds each undirected
    /// edge once and no self-loop — what [`crate::Graph::edges`] guarantees,
    /// and what [`Self::from_unique_edges`]'s callers promise.
    ///
    /// The membership test the general path in [`Self::from_edges`] runs per
    /// edge answers "no" every time on such a list, so there is nothing to
    /// drop. Counting the degrees first also lets each row be allocated once
    /// and each map be built once, instead of growing the row and inserting
    /// into the map edge by edge. Each row ends in the order the list visits
    /// it, which for a sorted list means a vertex sees its neighbours below it
    /// in increasing order and then those above it. With `index_rows` false no
    /// row gets a membership map, for a caller that is about to switch the
    /// graph to bitset mode and drop them anyway.
    fn fill_rows(&mut self, edges: &[(u32, u32)], index_rows: bool) {
        let mut degree = vec![0u32; self.adj.len()];
        for &(u, v) in edges {
            degree[u as usize] += 1;
            degree[v as usize] += 1;
        }
        for (row, &count) in self.adj.iter_mut().zip(degree.iter()) {
            row.reserve_exact(count as usize);
        }
        for &(u, v) in edges {
            self.adj[u as usize].push(v);
            self.adj[v as usize].push(u);
        }
        if index_rows {
            for vertex in 0..self.adj.len() {
                if self.adj[vertex].len() >= ROW_INDEX_THRESH {
                    build_row_index(&self.adj[vertex], &mut self.row_index[vertex]);
                }
            }
        }
        self.num_edges = edges.len();
    }

    /// Release the row maps. Bitset mode answers both questions they are there
    /// for, and `adj` stops being maintained, so keeping them would be memory
    /// spent on stale data.
    fn drop_row_indexes(&mut self) {
        for slot in self.row_index.iter_mut() {
            if slot.is_some() {
                *slot = None;
            }
        }
    }

    pub(super) fn len(&self) -> usize {
        self.adj.len()
    }

    pub(super) fn degree(&self, v: u32) -> usize {
        if self.bitset_words > 0 {
            self.bitset_degree_of(v)
        } else {
            self.adj[v as usize].len()
        }
    }

    pub(super) fn collect_live_nbrs_into(&self, v: u32, buf: &mut Vec<u32>) {
        let start_len = buf.len();
        if self.bitset_words > 0 {
            self.collect_live_nbrs_bs(v, buf);
        } else {
            buf.extend_from_slice(&self.adj[v as usize]);
        }
        // Both paths touch every live neighbour once; the bitset path also
        // walks every word of `v`'s row, including empty words.
        crate::meter::charge(
            ((buf.len() - start_len) as u64).saturating_add(self.bitset_words as u64),
        );
    }

    pub(super) fn contains_edge(&self, u: u32, v: u32) -> bool {
        if self.bitset_words > 0 {
            crate::meter::charge(1);
            self.contains_edge_bs(u, v)
        } else {
            crate::meter::charge(self.row_lookup_units(u));
            self.row_contains(u, v)
        }
    }

    /// Units one membership test on `vertex`'s row costs: a probe if the row
    /// is indexed, a scan of the whole row otherwise.
    #[inline]
    fn row_lookup_units(&self, vertex: u32) -> u64 {
        if self.row_index[vertex as usize].is_some() {
            1
        } else {
            self.adj[vertex as usize].len() as u64
        }
    }

    pub(super) fn add_edge(&mut self, u: u32, v: u32) -> bool {
        if u == v {
            return false;
        }
        if self.bitset_words > 0 {
            self.add_edge_bs(u, v)
        } else {
            if self.row_contains(u, v) {
                return false;
            }
            self.row_push(u, v);
            self.row_push(v, u);
            self.num_edges += 1;
            true
        }
    }

    /// Return a copy of `v`'s live neighbour list. In bitset mode this reads
    /// set bits directly and is correct even though `adj` itself goes stale.
    pub(super) fn live_neighbours(&self, v: u32) -> Vec<u32> {
        let mut neighbours = Vec::new();
        self.collect_live_nbrs_into(v, &mut neighbours);
        neighbours
    }

    /// Eliminate vertex `v` given its pre-collected live neighbours. Avoids
    /// the extra `live_neighbours` allocation when the caller already has
    /// them.
    pub(super) fn eliminate_with_nbrs(&mut self, v: u32, neighbours: &[u32]) {
        // The construction meter's single largest charge: one elimination is
        // the unit of work every goatd configuration loops over, so what this
        // costs sets the scale everything else in construction is charged
        // against.
        //
        // The sparse path's cost is not k² alone. For a neighbour whose row is
        // short, `eliminate_with_nbrs_marker` walks that whole row — once to
        // stamp it, and to find `v` in it — so it pays deg(u) before it pays
        // the k² fill test. A high-degree hub's row is indexed and costs a
        // probe instead; `nbr_scan_units` prices each neighbour accordingly so
        // the work clock tracks both row walks and k² fill tests.
        let k = neighbours.len() as u64;
        crate::meter::charge(if self.bitset_words > 0 {
            k.saturating_mul(self.bitset_words as u64)
        } else {
            self.nbr_scan_units(neighbours)
                .saturating_add(k.saturating_mul(k))
        });
        if self.bitset_words > 0 {
            self.eliminate_with_nbrs_bs(v, neighbours);
        } else {
            self.eliminate_with_nbrs_marker(v, neighbours);
        }
    }

    fn eliminate_with_nbrs_marker(&mut self, v: u32, neighbours: &[u32]) {
        // Every neighbour u gets the same question: which of v's other
        // neighbours are missing from u's row. Asked through u's membership
        // map, the k probes land in a different map for every u, and once k
        // is in the thousands those maps do not fit in cache together, so
        // nearly every probe misses and the loop waits on each one. Asked
        // through the marker, u's row is stamped with blind stores, which the
        // store buffer takes without stalling, and the k reads that follow
        // land on the bag's own slots, which stay in cache from one
        // neighbour to the next. So an indexed row is stamped too unless it
        // is far longer than the bag, where stamping it would pay its length
        // rather than the bag's and the map probe wins.
        //
        // The pushes are the missing neighbours in bag order and v leaves
        // each row by the same swap-remove, so a row ends up identical
        // whichever way its question was answered, and a map stays in step
        // with its row.
        let walk_limit = neighbours.len().saturating_mul(WALK_ROW_FACTOR);
        let ahead_of_walk = prefetching(self.elim_marker.len());
        let mut pushes: usize = 0;
        for &u_raw in neighbours {
            let u = u_raw as usize;
            let row = &mut self.adj[u];
            if row.len() > walk_limit
                && let Some(index) = self.row_index[u].as_deref_mut()
            {
                if let Some(position) = index.remove(&v) {
                    let position = position as usize;
                    let last = row.len() - 1;
                    let moved = row[last];
                    row.swap_remove(position);
                    if position != last {
                        index.insert(moved, position as u32);
                    }
                }
                for &w in neighbours {
                    if w != u_raw && !index.contains_key(&w) {
                        index.insert(w, row.len() as u32);
                        row.push(w);
                        pushes += 1;
                    }
                }
                continue;
            }
            let s = bump_stamp(&mut self.elim_stamp, &mut self.elim_marker);
            let marker = self.elim_marker.as_mut_slice();
            let mut v_pos = None;
            for (idx, &w) in row.iter().enumerate() {
                if ahead_of_walk && let Some(&ahead) = row.get(idx + PREFETCH_DISTANCE) {
                    prefetch(marker, ahead as usize);
                }
                if w == v {
                    v_pos = Some(idx);
                }
                marker[w as usize] = s;
            }
            marker[u] = s; // skip self-loop
            let mut index = self.row_index[u].as_deref_mut();
            if let Some(v_pos) = v_pos {
                let last = row.len() - 1;
                let moved = row[last];
                row.swap_remove(v_pos);
                if let Some(index) = index.as_deref_mut() {
                    index.remove(&v);
                    if v_pos != last {
                        index.insert(moved, v_pos as u32);
                    }
                }
            }
            match index {
                Some(index) => {
                    for &w in neighbours {
                        let wi = w as usize;
                        if marker[wi] != s {
                            marker[wi] = s;
                            index.insert(w, row.len() as u32);
                            row.push(w);
                            pushes += 1;
                        }
                    }
                }
                None => {
                    for &w in neighbours {
                        let wi = w as usize;
                        if marker[wi] != s {
                            marker[wi] = s;
                            row.push(w);
                            pushes += 1;
                        }
                    }
                    if row.len() >= ROW_INDEX_THRESH {
                        build_row_index(&self.adj[u], &mut self.row_index[u]);
                    }
                }
            }
        }
        self.clear_row(v);
        self.finish_elimination(v, neighbours.len(), pushes);
    }

    /// Deactivate `v` and settle the counts once its rows are done:
    /// `pushes` is the number of row entries the fill edges added.
    #[inline]
    fn finish_elimination(&mut self, v: u32, degree: usize, pushes: usize) {
        if self.active[v as usize] {
            self.active[v as usize] = false;
            self.num_active -= 1;
        }
        self.num_edges -= degree;
        self.num_edges += pushes / 2;
    }

    /// Take an isolated vertex out of the graph. It has no row to clear and no
    /// edge to account for, so only the active flag and its count move.
    pub(super) fn deactivate_isolated(&mut self, v: u32) {
        debug_assert_eq!(self.degree(v), 0, "vertex {v} still has a neighbour");
        self.active[v as usize] = false;
        self.num_active -= 1;
    }

    /// [`eliminate_with_nbrs`](Self::eliminate_with_nbrs) with the fill
    /// edges already known. A neighbour that gains nothing only loses `v`,
    /// and one that gains gets its edges without a pass to find them. The
    /// graph ends up as the unprepared elimination leaves it, row for row.
    pub(super) fn eliminate_prepared(
        &mut self,
        v: u32,
        neighbours: &[u32],
        fill: &PreparedFill<'_>,
    ) {
        if self.bitset_words > 0 {
            self.eliminate_prepared_bs(v, neighbours, fill);
            return;
        }
        let k = neighbours.len();
        debug_assert_eq!(fill.starts.len(), k + 1);
        debug_assert_eq!(fill.v_position.len(), k);
        let mut pushes = 0usize;
        for (i, &u_raw) in neighbours.iter().enumerate() {
            let u = u_raw as usize;
            let partners = &fill.partners[fill.starts[i] as usize..fill.starts[i + 1] as usize];
            debug_assert_eq!(partners.len(), fill.gained[u] as usize);
            let row = &mut self.adj[u];
            let index = self.row_index[u].as_deref_mut();
            let position = match &index {
                // The map has to drop v either way, and says where it was.
                Some(index) => {
                    index.get(&v).copied().expect("v is in its neighbour's row") as usize
                }
                None => fill.v_position[i] as usize,
            };
            debug_assert_eq!(row[position], v);
            let last = row.len() - 1;
            let moved = row[last];
            row.swap_remove(position);
            match index {
                Some(index) => {
                    index.remove(&v);
                    if position != last {
                        index.insert(moved, position as u32);
                    }
                    for &y in partners {
                        index.insert(y, row.len() as u32);
                        row.push(y);
                    }
                }
                None => {
                    row.extend_from_slice(partners);
                    if row.len() >= ROW_INDEX_THRESH {
                        build_row_index(&self.adj[u], &mut self.row_index[u]);
                    }
                }
            }
            pushes += partners.len();
        }
        self.clear_row(v);
        crate::meter::charge((k + pushes) as u64);
        self.finish_elimination(v, k, pushes);
    }

    /// Remove `v`, given its live neighbours, without filling — safe only
    /// when the caller has verified N(v) is already a clique (no fill edges
    /// needed). Cheaper than `eliminate_with_nbrs`: no stamp-marker work.
    pub(super) fn remove_without_fill_nbrs(&mut self, v: u32, nbrs: &[u32]) {
        // Simplicial elimination adds no fill, so there is no k² term. The
        // sparse path locates `v` in each neighbour's row, which costs a probe
        // on an indexed row and a scan of the row otherwise; the bitset path
        // clears one bit per neighbour and then zeroes `v`'s own row, so it
        // pays k plus one pass over the words.
        crate::meter::charge(if self.bitset_words > 0 {
            (nbrs.len() as u64).saturating_add(self.bitset_words as u64)
        } else {
            self.nbr_scan_units(nbrs)
        });
        if self.bitset_words > 0 {
            self.remove_without_fill_nbrs_bs(v, nbrs);
        } else {
            for &u in nbrs {
                self.row_swap_remove(u, v);
            }
            self.clear_row(v);
        }
        self.finish_elimination(v, nbrs.len(), 0);
    }

    /// Units the sparse elimination paths pay to find `v` in each row of
    /// `nbrs` — a probe per indexed row, a full pass over the others — as
    /// opposed to the size of the neighbourhood they are handed.
    ///
    /// The metering guard keeps the summation off the un-metered path: the
    /// units only bound an armed run's budget, and adding them up costs a
    /// probe per neighbour — the same probe the scan they price is reporting.
    /// An unarmed run charges less here and paces its clock reads by the
    /// iteration count instead, which is what that ceiling is for.
    #[inline]
    fn nbr_scan_units(&self, nbrs: &[u32]) -> u64 {
        if !crate::meter::is_armed() {
            return 0;
        }
        nbrs.iter().map(|&u| self.row_lookup_units(u)).sum()
    }
}
