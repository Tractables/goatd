//! Flow-based node-separator extraction via König-Egerváry: the minimum
//! vertex cover of the bipartite boundary graph induced by a partition is a
//! provably minimum separator derivable from that partition. goatd's
//! nested-dissection separator step.

/// Extract a minimum vertex cover of the bipartite graph induced by the
/// cross-edges of `part` over vertex set `0..n`, and return it as a list of
/// local vertex IDs (a valid node separator).
///
/// `edges` are undirected edges in local IDs; `part[v] ∈ {0,1}` is the side of
/// vertex `v`. Edges with both endpoints on the same side are ignored.
///
/// Also returns the two original partition sides after removing the separator.
pub(super) fn minimum_vertex_cover_separator(
    n: usize,
    edges: &[(u32, u32)],
    part: &[u8],
) -> SeparatorResult {
    // Four vertex arrays and a read of every edge before the matching, which
    // runs on the cut alone.
    crate::meter::charge((4 * n as u64).saturating_add(edges.len() as u64));
    let (boundary_a, boundary_b, adj) = build_bipartite_boundary(n, edges, part);
    let la = boundary_a.len();
    let lb = boundary_b.len();

    let (match_l, match_r) = max_bipartite_matching(la, lb, &adj);

    // König's construction: Z = vertices reachable from unmatched L via
    // alternating paths. Min vertex cover = (L \ Z) ∪ (R ∩ Z).
    let (in_z_l, in_z_r) = konig_reachable_set(la, lb, &adj, &match_l, &match_r);

    // Separator = (L \ Z) ∪ (R ∩ Z).
    let mut separator: Vec<u32> = Vec::new();
    let mut in_separator = vec![false; n];
    for (i, &v) in boundary_a.iter().enumerate() {
        if !in_z_l[i] {
            separator.push(v);
            in_separator[v as usize] = true;
        }
    }
    for (i, &v) in boundary_b.iter().enumerate() {
        if in_z_r[i] {
            separator.push(v);
            in_separator[v as usize] = true;
        }
    }

    let mut side_a: Vec<u32> = Vec::new();
    let mut side_b: Vec<u32> = Vec::new();
    for v in 0..n as u32 {
        if in_separator[v as usize] {
            continue;
        }
        if part[v as usize] == 0 {
            side_a.push(v);
        } else {
            side_b.push(v);
        }
    }

    SeparatorResult {
        side_a,
        side_b,
        separator,
    }
}

fn max_bipartite_matching(
    la: usize,
    lb: usize,
    adj: &[Vec<usize>],
) -> (Vec<Option<usize>>, Vec<Option<usize>>) {
    // Max matching via Kuhn's algorithm. Each left vertex's search carries its
    // own generation stamp instead of clearing a right-boundary flag array
    // before it: the same visited set, without the `la * lb` bytes of clearing
    // that a large boundary costs. No search stamps 0, so a fresh array reads
    // as unvisited.
    let mut match_l = vec![None; la];
    let mut match_r = vec![None; lb];
    let mut visited_r: Vec<u32> = vec![0; lb];
    let mut stack: Vec<KuhnFrame> = Vec::new();
    debug_assert!(la < u32::MAX as usize, "a left-side stamp has to fit u32");
    for u in 0..la {
        let generation = u as u32 + 1;
        try_kuhn(
            u,
            adj,
            &mut visited_r,
            generation,
            &mut match_l,
            &mut match_r,
            &mut stack,
        );
    }
    (match_l, match_r)
}

fn build_bipartite_boundary(
    n: usize,
    edges: &[(u32, u32)],
    part: &[u8],
) -> (Vec<u32>, Vec<u32>, Vec<Vec<usize>>) {
    const NOT_BOUNDARY: u32 = u32::MAX;
    const MARKED: u32 = u32::MAX - 1;

    // Side-0 and side-1 boundaries are disjoint, so one table records boundary
    // membership and then each boundary vertex's local side index.
    let mut idx = vec![NOT_BOUNDARY; n];
    let mut cross_edges: Vec<(u32, u32)> = Vec::new();
    for &(u, v) in edges {
        if part[u as usize] != part[v as usize] {
            let (a, b) = if part[u as usize] == 0 {
                (u, v)
            } else {
                (v, u)
            };
            idx[a as usize] = MARKED;
            idx[b as usize] = MARKED;
            cross_edges.push((a, b));
        }
    }
    let mut boundary_a: Vec<u32> = Vec::new();
    let mut boundary_b: Vec<u32> = Vec::new();
    for v in 0..n as u32 {
        if idx[v as usize] == MARKED {
            if part[v as usize] == 0 {
                idx[v as usize] = boundary_a.len() as u32;
                boundary_a.push(v);
            } else {
                idx[v as usize] = boundary_b.len() as u32;
                boundary_b.push(v);
            }
        }
    }

    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); boundary_a.len()];
    for &(a, b) in &cross_edges {
        let ai = idx[a as usize] as usize;
        let bi = idx[b as usize] as usize;
        adj[ai].push(bi);
    }
    for list in &mut adj {
        list.sort_unstable();
        list.dedup();
    }
    (boundary_a, boundary_b, adj)
}

fn konig_reachable_set(
    la: usize,
    lb: usize,
    adj: &[Vec<usize>],
    match_l: &[Option<usize>],
    match_r: &[Option<usize>],
) -> (Vec<bool>, Vec<bool>) {
    let mut in_z_l = vec![false; la];
    let mut in_z_r = vec![false; lb];
    let mut queue: Vec<usize> = Vec::new();
    for u in 0..la {
        if match_l[u].is_none() {
            in_z_l[u] = true;
            queue.push(u);
        }
    }
    while let Some(u) = queue.pop() {
        for &v in &adj[u] {
            if match_l[u] == Some(v) {
                continue;
            }
            if !in_z_r[v] {
                in_z_r[v] = true;
                if let Some(matched) = match_r[v]
                    && !in_z_l[matched]
                {
                    in_z_l[matched] = true;
                    queue.push(matched);
                }
            }
        }
    }
    (in_z_l, in_z_r)
}

pub(super) struct SeparatorResult {
    pub side_a: Vec<u32>,
    pub side_b: Vec<u32>,
    pub separator: Vec<u32>,
}

/// One level of the augmenting-path search: the left vertex being matched, and
/// how far its adjacency list has been scanned.
struct KuhnFrame {
    u: usize,
    cursor: usize,
}

/// Kuhn's augmenting-path matcher. Returns true iff `start` was (newly) matched.
///
/// Depth-first over alternating paths, with the search levels held on an
/// explicit stack rather than the call stack. Each level scans `adj[u]` in
/// order, marks a right vertex with `generation` the moment it is first tried,
/// and records its own pairing as control returns through it once a level below
/// reports success — so pairings are written deepest-first, exactly as the
/// recursion would unwind.
///
/// `generation` is this search's stamp in `visited_r`; every call gets one of
/// its own, so a mark another search left is not this one's.
fn try_kuhn(
    start: usize,
    adj: &[Vec<usize>],
    visited_r: &mut [u32],
    generation: u32,
    match_l: &mut [Option<usize>],
    match_r: &mut [Option<usize>],
    stack: &mut Vec<KuhnFrame>,
) -> bool {
    stack.clear();
    stack.push(KuhnFrame {
        u: start,
        cursor: 0,
    });
    // What the level below reported, waiting to be acted on by the level above:
    // `Some(true)` means the right vertex that level was tried with is now free
    // to take, `Some(false)` means keep scanning. `None` means nothing to
    // report — the current level has not descended yet.
    let mut reported: Option<bool> = None;

    while !stack.is_empty() {
        // `take` always: a report is consumed whether or not it succeeded. On
        // failure the level below found no augmenting path and this one resumes
        // scanning where it left off.
        if reported.take() == Some(true) {
            let level = stack.last().unwrap();
            // The edge this level was on: the one its cursor just passed.
            let (u, v) = (level.u, adj[level.u][level.cursor - 1]);
            match_l[u] = Some(v);
            match_r[v] = Some(u);
            stack.pop();
            reported = Some(true);
            continue;
        }

        let top = stack.len() - 1;
        let u = stack[top].u;
        let mut advanced = false;
        while stack[top].cursor < adj[u].len() {
            let v = adj[u][stack[top].cursor];
            stack[top].cursor += 1;
            if visited_r[v] == generation {
                continue;
            }
            visited_r[v] = generation;
            if let Some(matched) = match_r[v] {
                stack.push(KuhnFrame {
                    u: matched,
                    cursor: 0,
                });
            } else {
                // The pairing itself is recorded on the next iteration's
                // `reported.take()` branch above, not here.
                reported = Some(true);
            }
            advanced = true;
            break;
        }
        if !advanced {
            stack.pop();
            reported = Some(false);
        }
    }

    reported == Some(true)
}
