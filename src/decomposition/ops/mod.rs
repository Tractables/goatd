//! Tree-decomposition surgery: rooting a decomposition into a walkable
//! forest, projecting one onto a vertex subset, gluing two back together at a
//! shared separator, and standing two that share no vertex side by side.
//!
//! Every function here that returns a decomposition preserves the running
//! intersection property (RIP): a vertex's bags form a connected subtree of
//! the result whenever they did in the input. The per-function docs say how.

use std::collections::VecDeque;
use std::ops::ControlFlow;

use rustc_hash::{FxHashMap, FxHashSet};

use super::{TdBag, TreeDecomposition};
use crate::Error;

/// A decomposition rooted for a downward walk: what one breadth-first sweep
/// over the bag tree leaves behind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RootedForest {
    /// Bag indices in breadth-first order, so every bag follows its parent and
    /// precedes its children. Reversed, it is a leaves-first order.
    order: Vec<usize>,
    /// Each bag's parent. Component roots have no parent.
    parent: Vec<Option<usize>>,
    /// Each bag's distance from its component root.
    depth: Vec<usize>,
    /// The bag each component was entered at, in the order the walk entered
    /// them.
    component_roots: Vec<usize>,
}

impl RootedForest {
    /// Bag indices in breadth-first order.
    pub fn order(&self) -> &[usize] {
        &self.order
    }

    /// Each bag's parent; component roots contain `None`.
    pub fn parents(&self) -> &[Option<usize>] {
        &self.parent
    }

    /// Each bag's distance from its component root.
    pub fn depths(&self) -> &[usize] {
        &self.depth
    }

    /// The chosen root of each component.
    pub fn component_roots(&self) -> &[usize] {
        &self.component_roots
    }
}

/// Walk a bag forest breadth-first and report where each bag was reached from.
///
/// A decomposition need not be connected — a projection that drops a separator
/// leaves several components behind — so this roots a forest rather than a
/// tree: `roots` is tried in order, and each entry that a previous one has not
/// already reached opens a new component. Ending `roots` with `0..n` therefore
/// says "these bags first, then whatever they missed", and starting from
/// `0..n` alone says "no preference": either way every bag is reached exactly
/// once.
///
/// `visit` sees each bag as it leaves the queue together with its parent and
/// its distance from its component root, so a distance of zero marks a root,
/// and returns [`ControlFlow::Break`] to end the walk there. A bag's parent is
/// set when the bag is discovered and never changes, so a caller that wants
/// only the chain up to one bag can stop as soon as that bag is visited. The
/// returned entry is `None` for a component root and for any bag an early stop
/// left unreached.
fn walk_bag_forest(
    adj: &[Vec<usize>],
    roots: impl IntoIterator<Item = usize>,
    mut visit: impl FnMut(usize, Option<usize>, usize) -> ControlFlow<()>,
) -> Vec<Option<usize>> {
    let mut parent = vec![None; adj.len()];
    let mut visited = vec![false; adj.len()];
    let mut queue = VecDeque::new();
    for start in roots {
        if visited[start] {
            continue;
        }
        visited[start] = true;
        queue.push_back((start, 0usize));
        while let Some((bag, depth)) = queue.pop_front() {
            if visit(bag, parent[bag], depth).is_break() {
                return parent;
            }
            for &neighbour in &adj[bag] {
                if !visited[neighbour] {
                    visited[neighbour] = true;
                    parent[neighbour] = Some(bag);
                    queue.push_back((neighbour, depth + 1));
                }
            }
        }
    }
    parent
}

/// Root a bag forest at `roots` and keep everything one breadth-first walk
/// produces. `roots` is read as [`walk_bag_forest`] reads it.
fn rooted_forest_from_adjacency(
    adj: &[Vec<usize>],
    roots: impl IntoIterator<Item = usize>,
) -> RootedForest {
    let n = adj.len();
    let mut order = Vec::with_capacity(n);
    let mut depth = vec![0usize; n];
    let mut component_roots = Vec::new();
    let parent = walk_bag_forest(adj, roots, |bag, _, bag_depth| {
        order.push(bag);
        depth[bag] = bag_depth;
        if bag_depth == 0 {
            component_roots.push(bag);
        }
        ControlFlow::Continue(())
    });
    RootedForest {
        order,
        parent,
        depth,
        component_roots,
    }
}

/// Result of projecting a decomposition onto a vertex subset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Projection {
    decomposition: TreeDecomposition,
    local_to_original: Vec<u32>,
}

impl Projection {
    /// The projected decomposition, over local ids `0..k`.
    pub fn decomposition(&self) -> &TreeDecomposition {
        &self.decomposition
    }

    /// Maps each local vertex id back to the original vertex id.
    pub fn local_to_original(&self) -> &[u32] {
        &self.local_to_original
    }

    /// Consume the projection as `(decomposition, local_to_original)`.
    pub fn into_parts(self) -> (TreeDecomposition, Vec<u32>) {
        (self.decomposition, self.local_to_original)
    }
}

/// Project a tree decomposition onto a vertex subset, preserving the original
/// vertex ids (no renumbering).
///
/// Vertices outside `keep` are dropped from every bag, bags left empty are
/// contracted away, and each surviving bag is reattached to its nearest
/// surviving ancestor.
///
/// The running intersection property is preserved: dropping a vertex removes
/// it from a connected subtree of bags, so what remains for each retained
/// vertex is still a connected subtree.
///
/// Returns `None` when every projected bag would be empty.
pub(super) fn project_td_keeping_global_ids(
    td: &TreeDecomposition,
    keep: &[u32],
) -> Option<TreeDecomposition> {
    let keep: FxHashSet<u32> = keep.iter().copied().collect();
    project_bags_where(td, |v| keep.contains(&v))
}

/// [`project_td_keeping_global_ids`] for the vertex set less `vertex`, with
/// the ids above it lowered by one so the result is over `0..n - 1`. This is
/// what [`TreeDecomposition::project`] returns for that set, without the
/// hashed membership and relabelling a general subset needs: the vertex
/// reinsertion pass projects once per vertex of the graph.
pub(crate) fn project_dropping_vertex(
    td: &TreeDecomposition,
    vertex: u32,
) -> Option<TreeDecomposition> {
    if td.bags.is_empty() {
        return None;
    }

    let projected: Vec<Option<TdBag>> = td
        .bags
        .iter()
        .map(|bag| {
            let slice = bag.vertices();
            if bag.is_sorted() {
                let split = slice.partition_point(|&v| v < vertex);
                let mut after = split;
                while slice.get(after) == Some(&vertex) {
                    after += 1;
                }
                let len = split + (slice.len() - after);
                if len == 0 {
                    return None;
                }
                let mut out = Vec::with_capacity(len);
                out.extend_from_slice(&slice[..split]);
                out.extend(slice[after..].iter().map(|&v| v - 1));
                Some(TdBag::already_sorted(out))
            } else {
                let out: Vec<u32> = slice
                    .iter()
                    .copied()
                    .filter(|&v| v != vertex)
                    .map(|v| v - u32::from(v > vertex))
                    .collect();
                (!out.is_empty()).then(|| TdBag::new(out))
            }
        })
        .collect();

    assemble_projected(td, td.num_vertices.saturating_sub(1), projected)
}

/// The projection onto the vertices `keep` accepts, ids unchanged.
fn project_bags_where(
    td: &TreeDecomposition,
    keep: impl Fn(u32) -> bool,
) -> Option<TreeDecomposition> {
    if td.bags.is_empty() {
        return None;
    }

    // Each projected bag is gathered in one buffer and then copied out at the
    // length it reached, so a bag is one allocation of its own size rather
    // than a series of them as the filtered vertices come in.
    let mut gathered: Vec<u32> = Vec::new();
    let projected: Vec<Option<TdBag>> = td
        .bags
        .iter()
        .map(|bag| {
            gathered.clear();
            gathered.extend(bag.vertices.iter().copied().filter(|&v| keep(v)));
            if gathered.is_empty() {
                return None;
            }
            let vertices = gathered.as_slice().to_vec();
            // Dropping vertices from a bag leaves the rest in the order they
            // were in, so a bag that was in order needs neither a copy nor a
            // sort here.
            Some(if bag.is_sorted() {
                TdBag::already_sorted(vertices)
            } else {
                TdBag::new(vertices)
            })
        })
        .collect();

    assemble_projected(td, td.num_vertices, projected)
}

fn assemble_projected(
    td: &TreeDecomposition,
    num_vertices: u32,
    mut projected: Vec<Option<TdBag>>,
) -> Option<TreeDecomposition> {
    let n = td.bags.len();
    let non_empty: Vec<usize> = (0..n).filter(|&i| projected[i].is_some()).collect();
    if non_empty.is_empty() {
        return None;
    }

    let mut old_to_new = vec![None; n];
    for (new_i, &old_i) in non_empty.iter().enumerate() {
        old_to_new[old_i] = Some(new_i);
    }

    let mut new_adj: Vec<Vec<usize>> = vec![Vec::new(); non_empty.len()];
    let mut nearest_kept: Vec<Option<usize>> = vec![None; n];
    walk_bag_forest(&td.adj, 0..n, |bag, parent, _| {
        nearest_kept[bag] = parent.and_then(|p| old_to_new[p].or(nearest_kept[p]));
        ControlFlow::Continue(())
    });

    for (new_i, &old_i) in non_empty.iter().enumerate() {
        if let Some(new_j) = nearest_kept[old_i] {
            new_adj[new_i].push(new_j);
            new_adj[new_j].push(new_i);
        }
    }

    let new_bags: Vec<TdBag> = non_empty
        .into_iter()
        .map(|old_id| projected[old_id].take().expect("filtered non-empty"))
        .collect();

    Some(TreeDecomposition::from_parts(
        num_vertices,
        new_bags,
        new_adj,
    ))
}

/// Whether every vertex of `left` is also in `right`, reading each bag's
/// recorded order to pick how to look them up.
fn bag_is_subset(left: &TdBag, right: &TdBag) -> bool {
    if left.vertices.len() > right.vertices.len() {
        return false;
    }
    if !right.is_sorted() {
        return left
            .vertices
            .iter()
            .all(|vertex| right.vertices.contains(vertex));
    }
    if !left.is_sorted() {
        return left
            .vertices
            .iter()
            .all(|vertex| right.vertices.binary_search(vertex).is_ok());
    }

    // Both sides are non-decreasing, so the smallest and the largest vertex of
    // each are its first and last. A `left` reaching outside that range on
    // either side is not contained, which settles most pairs before the walk.
    let (Some(&low), Some(&high)) = (left.vertices.first(), left.vertices.last()) else {
        return true;
    };
    if right.vertices.first().is_none_or(|&first| low < first)
        || right.vertices.last().is_none_or(|&last| high > last)
    {
        return false;
    }

    // One walk over `right` then serves every vertex of `left`. The matched
    // position is not stepped over: if `left` repeats a vertex, the repeat
    // matches there again, and otherwise the search below moves past it on
    // its own. `rest` is what the walk has not passed yet. Each vertex is
    // found by a doubling search from the walk's position, so the walk costs
    // about `|left| log(|right| / |left|)` comparisons: as a merge where the
    // two bags are alike in size, and not a pass over a large `right` for a
    // small `left`, which the compaction meets once for each small bag
    // beside a large one.
    let mut rest = right.vertices.as_slice();
    for vertex in &left.vertices {
        let mut end = 1;
        while end < rest.len() && rest[end - 1] < *vertex {
            end *= 2;
        }
        let end = end.min(rest.len());
        let at = end / 2 + rest[end / 2..end].partition_point(|candidate| candidate < vertex);
        if at == rest.len() {
            return false;
        }
        rest = &rest[at..];
        if rest[0] != *vertex {
            return false;
        }
    }
    true
}

fn bags_equal(left: &TdBag, right: &TdBag) -> bool {
    if left.vertices.len() != right.vertices.len() {
        return false;
    }
    if left.is_sorted() && right.is_sorted() {
        left.vertices == right.vertices
    } else {
        bag_is_subset(left, right) && bag_is_subset(right, left)
    }
}

pub(crate) struct SubsumedBagCompaction {
    representative: Vec<usize>,
    total_bag_size: usize,
}

impl SubsumedBagCompaction {
    pub(crate) fn total_bag_size(&self) -> usize {
        self.total_bag_size
    }

    pub(crate) fn apply(self, decomposition: TreeDecomposition) -> TreeDecomposition {
        let bag_count = decomposition.bags.len();
        debug_assert_eq!(self.representative.len(), bag_count);
        if self
            .representative
            .iter()
            .enumerate()
            .all(|(bag, &representative)| bag == representative)
        {
            return decomposition;
        }

        let mut old_to_new = vec![usize::MAX; bag_count];
        let mut bags = Vec::new();
        for (old, bag) in decomposition.bags.into_iter().enumerate() {
            if self.representative[old] == old {
                old_to_new[old] = bags.len();
                bags.push(bag);
            }
        }

        let mut adj = vec![Vec::new(); bags.len()];
        for (left, neighbours) in decomposition.adj.iter().enumerate() {
            for &right in neighbours {
                if right <= left {
                    continue;
                }
                let left = old_to_new[self.representative[left]];
                let right = old_to_new[self.representative[right]];
                if left != right {
                    adj[left].push(right);
                    adj[right].push(left);
                }
            }
        }
        for neighbours in &mut adj {
            neighbours.sort_unstable();
            neighbours.dedup();
        }

        TreeDecomposition::from_parts(decomposition.num_vertices, bags, adj)
    }
}

impl TreeDecomposition {
    pub(crate) fn subsumed_bag_compaction(&self) -> SubsumedBagCompaction {
        let bag_count = self.bags.len();
        if bag_count < 2 {
            return SubsumedBagCompaction {
                representative: (0..bag_count).collect(),
                total_bag_size: self.total_bag_size(),
            };
        }

        let equal_rep = self.collapse_equal_bags(bag_count);
        let target = self.choose_subsuming_targets(bag_count, &equal_rep);
        let mut representative = vec![usize::MAX; bag_count];
        let mut total_bag_size = 0usize;
        for start in 0..bag_count {
            if equal_rep[start] != start {
                continue;
            }
            let mut root = start;
            while let Some(next) = target[root] {
                root = if representative[next] == usize::MAX {
                    next
                } else {
                    representative[next]
                };
            }
            let mut comp = start;
            while representative[comp] == usize::MAX {
                representative[comp] = root;
                let Some(next) = target[comp] else {
                    break;
                };
                comp = next;
            }
            // `start`'s representative is settled by now, either here or by an
            // earlier walk that passed through it, so a bag that stands for
            // itself can be counted without a second pass over the bags.
            if representative[start] == start {
                total_bag_size += self.bags[start].vertices.len();
            }
        }
        for (bag, &comp) in equal_rep.iter().enumerate() {
            representative[bag] = representative[comp];
        }

        SubsumedBagCompaction {
            representative,
            total_bag_size,
        }
    }

    fn collapse_equal_bags(&self, bag_count: usize) -> Vec<usize> {
        // Connected components of adjacent equal-content bags collapse to their
        // lowest bag index before strict-superset targets are chosen, so a chain
        // of equal bags next to a larger bag folds into that superset in one pass.
        let mut equal_rep = vec![usize::MAX; bag_count];
        let mut stack = Vec::new();
        for start in 0..bag_count {
            if equal_rep[start] != usize::MAX {
                continue;
            }
            equal_rep[start] = start;
            let bag_size = self.bags[start].vertices.len();
            for &neighbour in &self.adj[start] {
                if equal_rep[neighbour] == usize::MAX
                    && self.bags[neighbour].vertices.len() == bag_size
                    && bags_equal(&self.bags[start], &self.bags[neighbour])
                {
                    equal_rep[neighbour] = start;
                    stack.push(neighbour);
                }
            }
            while let Some(bag) = stack.pop() {
                for &neighbour in &self.adj[bag] {
                    if equal_rep[neighbour] == usize::MAX
                        && self.bags[neighbour].vertices.len() == bag_size
                        && bags_equal(&self.bags[start], &self.bags[neighbour])
                    {
                        equal_rep[neighbour] = start;
                        stack.push(neighbour);
                    }
                }
            }
        }
        equal_rep
    }

    fn choose_subsuming_targets(
        &self,
        bag_count: usize,
        equal_rep: &[usize],
    ) -> Vec<Option<usize>> {
        // Each equal-bag component chooses at most one adjacent strict-superset
        // component. Strict containment points toward a strictly larger bag, so
        // these links cannot cycle.
        let mut target: Vec<Option<usize>> = vec![None; bag_count];
        for (bag, &comp) in equal_rep.iter().enumerate() {
            let bag_size = self.bags[comp].vertices.len();
            let chosen = &mut target[comp];
            for &neighbour in &self.adj[bag] {
                let neighbour_size = self.bags[neighbour].vertices.len();
                if neighbour_size <= bag_size {
                    continue;
                }
                let neighbour_comp = equal_rep[neighbour];
                // Whether this neighbour would win the choice is settled by
                // the two sizes and the two indices, so it is settled before
                // the bags are compared: a neighbour that loses to the one
                // already chosen never needs the subset test at all, and that
                // test is the dominant cost of the compaction.
                let replace = chosen.is_none_or(|current| {
                    let current_size = self.bags[current].vertices.len();
                    neighbour_size > current_size
                        || (neighbour_size == current_size && neighbour_comp < current)
                });
                if replace && bag_is_subset(&self.bags[comp], &self.bags[neighbour_comp]) {
                    *chosen = Some(neighbour_comp);
                }
            }
        }
        target
    }

    /// Root this decomposition's bag forest and walk it breadth-first.
    ///
    /// Each entry in `roots` that has not already been reached opens a new
    /// component. Any component not named in `roots` is then rooted at its
    /// first bag, so every bag occurs in the result.
    ///
    /// # Errors
    ///
    /// Returns an error when a root is not a bag index.
    pub fn rooted_forest(
        &self,
        roots: impl IntoIterator<Item = usize>,
    ) -> Result<RootedForest, Error> {
        let roots: Vec<usize> = roots.into_iter().collect();
        if let Some(&root) = roots.iter().find(|&&root| root >= self.bags.len()) {
            return Err(Error::InvalidInput(format!(
                "root bag {root} is outside 0..{}",
                self.bags.len()
            )));
        }
        Ok(rooted_forest_from_adjacency(
            &self.adj,
            roots.into_iter().chain(0..self.bags.len()),
        ))
    }

    /// Project onto `keep`, renumbering its sorted unique vertex ids to `0..k`.
    /// Projecting onto an empty set returns an empty decomposition. The result
    /// numbers its vertices `0..k` and [`Projection::local_to_original`] maps
    /// them back.
    ///
    /// # Errors
    ///
    /// Returns an error when a requested vertex is outside this
    /// decomposition's vertex range or occurs in no bag.
    pub fn project(&self, keep: &[u32]) -> Result<Projection, Error> {
        let mut sorted: Vec<u32> = keep.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        if let Some(&vertex) = sorted.iter().find(|&&vertex| vertex >= self.num_vertices) {
            return Err(Error::InvalidInput(format!(
                "projected vertex {vertex} is outside 0..{}",
                self.num_vertices
            )));
        }
        if sorted.is_empty() {
            return Ok(Projection {
                decomposition: TreeDecomposition::from_parts(0, Vec::new(), Vec::new()),
                local_to_original: Vec::new(),
            });
        }
        let global_to_local = index_by_vertex(&sorted);

        let Some(mut projected) = project_bags_where(self, |v| global_to_local.contains_key(&v))
        else {
            return Err(Error::InvalidDecomposition(
                "none of the projected vertices occurs in a bag".into(),
            ));
        };

        // Relabelling is order-preserving (a local id is the rank of its global
        // id in `sorted`), so bags that came back sorted by global id stay
        // sorted.
        let mut represented = vec![false; sorted.len()];
        for bag in &mut projected.bags {
            bag.relabel_ascending(|v| {
                let local = global_to_local[&v];
                represented[local as usize] = true;
                local
            });
        }
        if let Some(local) = represented.iter().position(|&seen| !seen) {
            return Err(Error::InvalidDecomposition(format!(
                "projected vertex {} occurs in no bag",
                sorted[local]
            )));
        }
        projected.num_vertices = sorted.len() as u32;

        Ok(Projection {
            decomposition: projected,
            local_to_original: sorted,
        })
    }
}

/// Map each vertex in `subset` to its position `0..subset.len()`.
fn index_by_vertex(subset: &[u32]) -> FxHashMap<u32, u32> {
    subset
        .iter()
        .enumerate()
        .map(|(i, &v)| (v, i as u32))
        .collect()
}

// ---------------------------------------------------------------------------
// Separator glue
// ---------------------------------------------------------------------------

/// Find one bag that contains every vertex in `sep`, augmenting the
/// decomposition if necessary. Returns the index of that bag.
///
/// Strategy: pick the bag with the largest intersection with `sep`, then for
/// each missing `v ∈ sep`, BFS from a bag that contains `v` to the anchor bag
/// and add `v` to every bag on the path. This preserves RIP: `v`'s original
/// bag-subtree is extended by a connected path of bags, all containing `v`. A
/// `v` whose bag is in another component has no such path, so the two
/// components are joined by one edge first — see the branch below.
///
/// Bag widths may grow by up to `|sep \ anchor_bag|` in the worst case; the
/// refinement's `(width, total_bag_size)` guard catches cases where this
/// growth wipes out the benefit of the cut.
fn augment_for_separator(td: &mut TreeDecomposition, sep: &[u32]) -> Option<usize> {
    if td.bags.is_empty() {
        return None;
    }

    let sep_set: FxHashSet<u32> = sep.iter().copied().collect();

    let anchor = (0..td.bags.len()).max_by_key(|&i| {
        td.bags[i]
            .vertices
            .iter()
            .filter(|v| sep_set.contains(v))
            .count()
    })?;

    // Precompute each separator vertex's lowest-index holder; later insertions
    // only push the vertex currently being processed.
    let mut first_holder: FxHashMap<u32, usize> = FxHashMap::default();
    for (index, bag) in td.bags.iter().enumerate() {
        for &vertex in &bag.vertices {
            if sep_set.contains(&vertex) {
                first_holder.entry(vertex).or_insert(index);
            }
        }
    }

    for &v in sep {
        if td.bags[anchor].vertices.contains(&v) {
            continue;
        }
        let src = *first_holder.get(&v)?;
        if src != anchor {
            match bag_path_bfs(&td.adj, src, anchor) {
                Some(path) => {
                    for &b in &path {
                        if !td.bags[b].vertices.contains(&v) {
                            td.bags[b].push_unordered(v);
                        }
                    }
                }
                None => {
                    // `v`'s bag is in another component, so there is no path of
                    // bags to carry it along and writing it into both ends
                    // would leave its bags disconnected. One edge joins the two
                    // components first: between two components it can close no
                    // cycle, and it disconnects no vertex's bags, so `v` then
                    // travels it the way it would any other edge.
                    td.adj[src].push(anchor);
                    td.adj[anchor].push(src);
                    td.bags[anchor].push_unordered(v);
                }
            }
        }
    }

    // `push_unordered` clears the order flag on exactly the bags the loop
    // wrote to, so those are the ones that need the sort. The rest are in
    // ascending order already, and neither side can bring a repeat: both are
    // projections of a validated decomposition, and the two writes above skip
    // a vertex the bag holds.
    for bag in td.bags.iter_mut() {
        if !bag.is_sorted() {
            bag.sort_dedup();
        }
    }

    Some(anchor)
}

/// Shortest path between two bag indices in the bag tree. Returns the
/// sequence of bag indices from `src` to `dst` inclusive, or `None` when the
/// two are in different components and no path exists.
fn bag_path_bfs(adj: &[Vec<usize>], src: usize, dst: usize) -> Option<Vec<usize>> {
    if src == dst {
        return Some(vec![src]);
    }
    // Every bag on the path is discovered before `dst` leaves the queue, so
    // the walk can stop there: the chain it leaves behind is the one a walk
    // over the whole component would leave.
    let parent = walk_bag_forest(adj, [src], |bag, _, _| {
        if bag == dst {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    });
    let mut path = vec![dst];
    let mut x = dst;
    while x != src {
        x = parent[x]?;
        path.push(x);
    }
    path.reverse();
    Some(path)
}

/// Glue two tree decompositions at a shared separator.
///
/// Both `td_a` and `td_b` must have already been projected to retain every
/// vertex in `sep` (the caller enforces this by passing `side ∪ sep` as the
/// keep-set to [`project_td_keeping_global_ids`]). Vertex ids are preserved
/// across both inputs.
///
/// The glued decomposition gets a new bag 0 containing exactly `sep`, with the
/// anchor bag from each side attached as a neighbour. Each side's bags are
/// augmented (if needed) so their anchor contains every `sep` vertex,
/// preserving RIP for the glued tree.
pub(super) fn glue_at_separator(
    mut td_a: TreeDecomposition,
    mut td_b: TreeDecomposition,
    sep: &[u32],
) -> Option<TreeDecomposition> {
    if td_a.num_vertices != td_b.num_vertices {
        return None;
    }
    let num_vertices = td_a.num_vertices;
    let anchor_a = augment_for_separator(&mut td_a, sep)?;
    let anchor_b = augment_for_separator(&mut td_b, sep)?;

    let mut sep_sorted: Vec<u32> = sep.to_vec();
    sep_sorted.sort_unstable();
    sep_sorted.dedup();
    let sep_bag = TdBag::new(sep_sorted);

    let a_len = td_a.bags.len();
    let b_len = td_b.bags.len();
    let mut bags: Vec<TdBag> = Vec::with_capacity(1 + a_len + b_len);
    bags.push(sep_bag);
    bags.extend(td_a.bags);
    bags.extend(td_b.bags);

    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); bags.len()];

    let a_offset = 1;
    for (i, nbs) in td_a.adj.into_iter().enumerate() {
        for nb in nbs {
            if nb > i {
                adj[a_offset + i].push(a_offset + nb);
                adj[a_offset + nb].push(a_offset + i);
            }
        }
    }
    let b_offset = a_offset + a_len;
    for (i, nbs) in td_b.adj.into_iter().enumerate() {
        for nb in nbs {
            if nb > i {
                adj[b_offset + i].push(b_offset + nb);
                adj[b_offset + nb].push(b_offset + i);
            }
        }
    }

    adj[0].push(a_offset + anchor_a);
    adj[a_offset + anchor_a].push(0);
    adj[0].push(b_offset + anchor_b);
    adj[b_offset + anchor_b].push(0);

    Some(TreeDecomposition::from_parts(num_vertices, bags, adj))
}

/// Stand two decompositions of the same graph side by side, joined by nothing.
///
/// The caller passes two projections that share no vertex and whose vertices
/// have no edge between them, so neither side constrains the other and a bag
/// joining them would only carry vertices that nothing needs. The result is a
/// forest, which [`TreeDecomposition::validate`] accepts and
/// [`TreeDecomposition::write_td`] writes by linking the component roots.
///
/// The running intersection property survives because each vertex keeps all
/// of its bags on one side, where they were already connected.
///
/// Returns `None` when the two decompositions are over different vertex counts.
pub(super) fn disjoint_union(
    left: TreeDecomposition,
    right: TreeDecomposition,
) -> Option<TreeDecomposition> {
    if left.num_vertices != right.num_vertices {
        return None;
    }
    let num_vertices = left.num_vertices;
    let offset = left.bags.len();
    let mut bags = left.bags;
    bags.extend(right.bags);
    let mut adj = left.adj;
    adj.reserve(right.adj.len());
    for neighbours in right.adj {
        adj.push(neighbours.into_iter().map(|bag| bag + offset).collect());
    }
    Some(TreeDecomposition::from_parts(num_vertices, bags, adj))
}

#[cfg(test)]
mod tests;
