//! The graph every decomposer here takes: an edge list over `0..num_vertices`.

use rustc_hash::FxHashMap;

use crate::Error;

/// Graphs up to this size always use a dense `Vec<u32>` lookup in
/// [`Graph::induced_subgraph`] (at most 16 KiB). Above it, a dense lookup is
/// used only when the subset covers at least `1 / DENSE_LOOKUP_DENSITY_DENOM`
/// of the vertices.
const DENSE_LOOKUP_VERTEX_LIMIT: usize = 4096;
const DENSE_LOOKUP_DENSITY_DENOM: usize = 8;

/// An undirected graph as an edge list.
///
/// [`Graph::new`] puts any edge list in canonical form.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Graph {
    /// The vertices are `0..num_vertices`.
    pub(crate) num_vertices: u32,
    /// Sorted, deduplicated `(u, v)` with `u < v`, 0-indexed.
    pub(crate) edges: Vec<(u32, u32)>,
}

impl Graph {
    /// The graph over `0..num_vertices` with these edges, in either orientation
    /// and any order; self-loops are dropped.
    ///
    /// # Panics
    ///
    /// Panics if an edge endpoint is outside `0..num_vertices`. Use
    /// [`Graph::try_new`] when endpoints are not already trusted.
    pub fn new(num_vertices: u32, edges: impl IntoIterator<Item = (u32, u32)>) -> Self {
        Self::try_new(num_vertices, edges).unwrap_or_else(|error| panic!("{error}"))
    }

    /// Build a graph, returning an error for an out-of-range edge endpoint.
    /// Self-loops are dropped and repeated undirected edges are kept once.
    pub fn try_new(
        num_vertices: u32,
        edges: impl IntoIterator<Item = (u32, u32)>,
    ) -> Result<Self, Error> {
        let edges = edges.into_iter();
        let mut canonical = CanonicalEdges::with_capacity(edges.size_hint().0);
        for (left, right) in edges {
            if left >= num_vertices || right >= num_vertices {
                return Err(Error::InvalidInput(format!(
                    "graph edge ({left}, {right}) has an endpoint outside 0..{num_vertices}"
                )));
            }
            canonical.push(left, right);
        }
        Ok(Graph {
            num_vertices,
            edges: canonical.finish(),
        })
    }

    /// Number of vertices, with ids `0..num_vertices()`.
    pub fn num_vertices(&self) -> u32 {
        self.num_vertices
    }

    /// Canonical undirected edges, sorted and deduplicated with `u < v`.
    pub fn edges(&self) -> &[(u32, u32)] {
        &self.edges
    }

    /// The subgraph induced by `vertices`, with `vertices[i]` renumbered to
    /// local vertex `i`.
    ///
    /// # Errors
    ///
    /// Returns an error when a vertex is repeated or outside this graph.
    pub fn induced_subgraph(&self, vertices: &[u32]) -> Result<Self, Error> {
        if vertices.len() > u32::MAX as usize {
            return Err(Error::InvalidInput(format!(
                "induced subgraph has {} vertices, which does not fit in u32",
                vertices.len()
            )));
        }
        if vertices.is_empty() {
            // Keep the full edge-list charge unchanged for metered runs.
            crate::meter::charge(self.edges.len() as u64);
            return Ok(Graph {
                num_vertices: 0,
                edges: Vec::new(),
            });
        }
        if vertices.len() == 1 {
            index_unique_vertices(self.num_vertices, vertices, |_, _| true)?;
            crate::meter::charge(self.edges.len() as u64);
            return Ok(Graph {
                num_vertices: 1,
                edges: Vec::new(),
            });
        }

        let num_vertices = self.num_vertices as usize;
        let use_dense = num_vertices <= DENSE_LOOKUP_VERTEX_LIMIT
            || vertices.len().saturating_mul(DENSE_LOOKUP_DENSITY_DENOM) >= num_vertices;

        let edges = if use_dense {
            let mut position = vec![NOT_IN_SET; num_vertices];
            let (strictly_ascending, min_v, max_v) =
                index_unique_vertices(self.num_vertices, vertices, |vertex, local_id| {
                    let slot = &mut position[vertex as usize];
                    if *slot != NOT_IN_SET {
                        return false;
                    }
                    *slot = local_id;
                    true
                })?;
            crate::meter::charge(self.edges.len() as u64);
            collect_induced_edges(
                self.edge_slice_for_range(min_v, max_v),
                strictly_ascending,
                |v| {
                    let local = position[v as usize];
                    (local != NOT_IN_SET).then_some(local)
                },
            )
        } else {
            let mut position =
                FxHashMap::with_capacity_and_hasher(vertices.len(), Default::default());
            let (strictly_ascending, min_v, max_v) =
                index_unique_vertices(self.num_vertices, vertices, |vertex, local_id| {
                    position.insert(vertex, local_id).is_none()
                })?;
            crate::meter::charge(self.edges.len() as u64);
            collect_induced_edges(
                self.edge_slice_for_range(min_v, max_v),
                strictly_ascending,
                |v| position.get(&v).copied(),
            )
        };

        Ok(Graph {
            num_vertices: vertices.len() as u32,
            edges,
        })
    }

    /// Narrow `self.edges` to the slice that can hold an edge with both
    /// endpoints in `min_v..=max_v`.
    ///
    /// Because `self.edges` is sorted by `(u, v)` with `u < v`, every induced
    /// edge satisfies `min_v <= u < max_v`.
    fn edge_slice_for_range(&self, min_v: u32, max_v: u32) -> &[(u32, u32)] {
        if self.edges.is_empty() || min_v >= max_v {
            return &[];
        }
        let start = if min_v == 0 {
            0
        } else {
            self.edges.partition_point(|&(u, _)| u < min_v)
        };
        let end = if max_v + 1 == self.num_vertices {
            self.edges.len()
        } else {
            start + self.edges[start..].partition_point(|&(u, _)| u < max_v)
        };
        &self.edges[start..end]
    }
}

/// Validate `vertices` against `0..num_vertices` with no duplicates, passing
/// each `(vertex, local_id)` to `record` (which returns `false` on a repeat).
///
/// Returns `(strictly_ascending, min_v, max_v)` over `vertices`.
fn index_unique_vertices(
    num_vertices: u32,
    vertices: &[u32],
    mut record: impl FnMut(u32, u32) -> bool,
) -> Result<(bool, u32, u32), Error> {
    let mut strictly_ascending = true;
    let mut min_v = u32::MAX;
    let mut max_v = 0u32;
    let mut prev = 0u32;
    for (local_id, &vertex) in vertices.iter().enumerate() {
        if vertex >= num_vertices {
            return Err(Error::InvalidInput(format!(
                "induced-subgraph vertex {vertex} is outside 0..{num_vertices}"
            )));
        }
        if !record(vertex, local_id as u32) {
            return Err(Error::InvalidInput(format!(
                "induced-subgraph vertex {vertex} occurs more than once"
            )));
        }
        if local_id > 0 && vertex <= prev {
            strictly_ascending = false;
        }
        prev = vertex;
        min_v = min_v.min(vertex);
        max_v = max_v.max(vertex);
    }
    Ok((strictly_ascending, min_v, max_v))
}

/// Collect canonical local edges from a slice of canonical `edges` (`u < v`,
/// strictly ascending) through an injective `lookup`.
///
/// When `strictly_ascending` is true, `lookup` preserves order so mapped edges
/// already satisfy `lu < lv` in strictly ascending order. Otherwise edges are
/// oriented inline and sorted; no self-loop removal or deduplication is needed
/// because `edges` is simple and `lookup` is injective.
fn collect_induced_edges(
    edges: &[(u32, u32)],
    strictly_ascending: bool,
    lookup: impl Fn(u32) -> Option<u32>,
) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    if strictly_ascending {
        for &(u, v) in edges {
            if let Some(lu) = lookup(u)
                && let Some(lv) = lookup(v)
            {
                debug_assert!(lu < lv);
                out.push((lu, lv));
            }
        }
    } else {
        for &(u, v) in edges {
            if let Some(lu) = lookup(u)
                && let Some(lv) = lookup(v)
            {
                debug_assert!(lu != lv);
                out.push(if lu < lv { (lu, lv) } else { (lv, lu) });
            }
        }
        out.sort_unstable();
    }
    out
}

/// Collects undirected edges into canonical form (no self-loops, `u < v`,
/// strictly ascending, deduplicated), skipping the sort when inputs already
/// arrive strictly ascending.
pub(crate) struct CanonicalEdges {
    edges: Vec<(u32, u32)>,
    strictly_ascending: bool,
}

impl CanonicalEdges {
    pub(crate) fn with_capacity(capacity: usize) -> Self {
        Self {
            edges: Vec::with_capacity(capacity),
            strictly_ascending: true,
        }
    }

    pub(crate) fn reserve(&mut self, additional: usize) {
        self.edges.reserve(additional);
    }

    #[inline]
    pub(crate) fn push(&mut self, left: u32, right: u32) {
        if left == right {
            return;
        }
        let edge = if left < right {
            (left, right)
        } else {
            (right, left)
        };
        if self.strictly_ascending
            && let Some(&prev) = self.edges.last()
        {
            self.strictly_ascending = prev < edge;
        }
        self.edges.push(edge);
    }

    pub(crate) fn finish(mut self) -> Vec<(u32, u32)> {
        if !self.strictly_ascending {
            self.edges.sort_unstable();
            self.edges.dedup();
        }
        self.edges
    }
}

/// Put an edge list in the form [`Graph::edges`] describes.
#[cfg(test)]
pub(crate) fn canonical_edges(edges: Vec<(u32, u32)>) -> Vec<(u32, u32)> {
    let mut canonical = CanonicalEdges::with_capacity(edges.len());
    for (u, v) in edges {
        canonical.push(u, v);
    }
    canonical.finish()
}

/// The edges of `edges` induced on `subset`, renumbered so that vertex
/// `subset[i]` becomes local id `i`, in the form [`Graph::edges`] describes.
/// A caller maps back through `subset` before touching the original ids again.
///
/// `local` is the scratch index the renumbering runs through; it comes back
/// with no vertex marked, and every endpoint of `edges` must be inside it.
#[cfg(test)]
pub(crate) fn induced_edges(
    edges: &[(u32, u32)],
    subset: &[u32],
    local: &mut LocalIds,
) -> Vec<(u32, u32)> {
    // Charged at the length of the FULL list, because that is what the
    // restriction reads: a caller recursing over a large graph tests every
    // edge for containment at every level, so on a deep recursion this scan —
    // not the partition or the elimination that follows it — is where the
    // level's work goes.
    crate::meter::charge(edges.len() as u64);
    let out: Vec<(u32, u32)> = local.marking(subset, |position| {
        edges
            .iter()
            .filter_map(|&(u, v)| {
                let (lu, lv) = (position[u as usize], position[v as usize]);
                (lu != NOT_IN_SET && lv != NOT_IN_SET).then_some((lu, lv))
            })
            .collect()
    });
    canonical_edges(out)
}

/// The map `subset[i] -> i`, for a caller that keeps the map itself rather
/// than renumbering one list through [`LocalIds`].
pub(crate) fn index_by_vertex(subset: &[u32]) -> FxHashMap<u32, u32> {
    subset
        .iter()
        .enumerate()
        .map(|(i, &v)| (v, i as u32))
        .collect()
}

/// The entry for a vertex that is not in the set currently marked.
pub(crate) const NOT_IN_SET: u32 = u32::MAX;

/// One array over all of a graph's vertices, holding each vertex's position in
/// the set a caller is working on.
///
/// Nested dissection renumbers the same edge list three times per level — once
/// for the bisector and once for each side it recurses on — so each lookup is
/// one array read rather than a hash. Marking a set and clearing it again are
/// both linear in the set, so the array itself is never scanned.
pub(crate) struct LocalIds {
    position: Vec<u32>,
}

impl LocalIds {
    /// Room for the vertex ids `0..vertices`, nothing marked.
    pub(crate) fn new(vertices: usize) -> Self {
        Self {
            position: vec![NOT_IN_SET; vertices],
        }
    }

    /// Run `body` with `set[i]` marked at `i` and every other vertex left at
    /// [`NOT_IN_SET`], then clear the marks again. `set` holds each vertex once.
    pub(crate) fn marking<T>(&mut self, set: &[u32], body: impl FnOnce(&[u32]) -> T) -> T {
        for (position, &vertex) in set.iter().enumerate() {
            self.position[vertex as usize] = position as u32;
        }
        let result = body(&self.position);
        for &vertex in set {
            self.position[vertex as usize] = NOT_IN_SET;
        }
        result
    }
}

#[cfg(test)]
mod tests;
