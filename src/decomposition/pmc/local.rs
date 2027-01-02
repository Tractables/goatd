//! Local re-triangulation between the incumbent and other pooled decompositions.
//!
//! Pairs widest bags `X` of the incumbent with non-crossing bags `Y` from
//! pooled decompositions (Tamaki 2022, section 3), triangulates the local piece
//! `U = N[C] ∩ N[D]`, adds cliques within the current width to the bag pool,
//! and re-runs [`super::search`]. Small pieces (at most `BASE_SIZE` vertices)
//! use multiple draws and a local DP pass.

use std::time::Instant;

use super::merge::{Loop, bags_of};
use super::sets::{Adjacency, Scratch, VertexSet};
use super::{BagPool, List, search};
use crate::deadline::expired;
use crate::{Graph, TreeDecomposition};

/// Pieces small enough for several draws and a programme of their own. The
/// paper's `BASE_SIZE`, which is where it switches from a greedy triangulation
/// to an exact one.
const BASE_SIZE: usize = 60;
/// Draws taken of a small piece.
const SMALL_PIECE_DRAWS: usize = 8;
/// Bags of the answer paired with each pooled tree, widest first.
const ANCHORS_PER_TREE: usize = 16;
/// Passes over the pooled trees.
const ROUNDS: usize = 2;

/// Add the cliques of the local re-triangulations between `start` and the other
/// trees in `pool`, and search the longer list.
///
/// Returns a decomposition only where it is narrower than `start`; `None` where
/// the pool is empty, the deadline passes, or the search would exceed its
/// [`super::Limits`].
pub(crate) fn local_merge(
    pool: &BagPool,
    graph: &Graph,
    start: &TreeDecomposition,
    seed: u64,
    deadline: Option<Instant>,
) -> Option<TreeDecomposition> {
    if pool.is_empty() || expired(deadline) {
        return None;
    }
    let adjacency = Adjacency::of(graph)?;
    let sources = pool.assemble_by_source(graph, &adjacency, deadline);
    if sources.is_empty() {
        return None;
    }
    let mut state = Loop::new(graph, &adjacency, pool.limits, seed);
    let mut scratch = Scratch::new(&adjacency);
    // The list begins with the answer's own bags, so the programme over it
    // cannot come back wider than the answer, and the pool's on top of them.
    let mut list = List::new(bags_of(start, &adjacency), pool.limits);
    for source in &sources {
        for bag in source {
            if list.full() {
                return None;
            }
            list.add(bag.clone());
        }
    }
    if list.full() {
        return None;
    }
    let mut best = start.clone();
    // The anchors, and for each of them the reach a partner has to lie in, are
    // a function of `best` alone. `best` moves only where a search below beats
    // it, so the splits behind them are taken once for it rather than once per
    // pooled tree and once per round.
    let mut reaches = anchor_reaches(&state, &best, &adjacency, &mut scratch);
    for _ in 0..ROUNDS {
        let mut round_moved = false;
        for partners in &sources {
            if expired(deadline) || list.full() {
                break;
            }
            let width = best.treewidth();
            let mut fresh = false;
            for (anchor, inside) in &reaches {
                if expired(deadline) || list.full() {
                    break;
                }
                let focuses = state.focuses_against(
                    anchor,
                    inside,
                    partners,
                    width as usize,
                    &mut scratch,
                    deadline,
                );
                for focus in focuses {
                    if expired(deadline) || list.full() {
                        break;
                    }
                    let draws = if focus.len() <= BASE_SIZE {
                        SMALL_PIECE_DRAWS
                    } else {
                        1
                    };
                    let cliques = state.triangulate_pooled(
                        &focus,
                        width,
                        draws,
                        &list.held,
                        &mut scratch,
                        deadline,
                    );
                    for clique in cliques {
                        fresh |= list.add(clique);
                    }
                }
            }
            if !fresh || expired(deadline) {
                continue;
            }
            let Some(built) = search(&list.bags, graph, &adjacency, pool.limits, deadline) else {
                break;
            };
            if built.quality_key() < best.quality_key() {
                best = built;
                round_moved = true;
                // At width k no tree of width k or less has a bag of more than
                // k + 2 vertices, so the list drops them: they are what the
                // merges would otherwise pile up.
                list.trim(best.treewidth() as usize + 2);
                if list.full() {
                    break;
                }
                reaches = anchor_reaches(&state, &best, &adjacency, &mut scratch);
            }
        }
        if !round_moved || list.full() {
            break;
        }
    }
    (best.quality_key() < start.quality_key()).then_some(best)
}

/// Each anchor of `answer` with the reach a partner of it has to lie inside.
/// An anchor whose removal leaves nothing is dropped: it has no partner.
fn anchor_reaches(
    state: &Loop<'_>,
    answer: &TreeDecomposition,
    adjacency: &Adjacency,
    scratch: &mut Scratch,
) -> Vec<(VertexSet, VertexSet)> {
    anchors(answer, adjacency)
        .into_iter()
        .filter_map(|anchor| {
            let inside = state.anchor_reach(&anchor, scratch)?;
            Some((anchor, inside))
        })
        .collect()
}

/// The bags of `answer` to re-triangulate around, widest first.
fn anchors(answer: &TreeDecomposition, adjacency: &Adjacency) -> Vec<VertexSet> {
    let mut order = super::bags_widest_first(answer);
    order.truncate(ANCHORS_PER_TREE);
    order
        .into_iter()
        .map(|index| adjacency.set_of(answer.bags()[index].vertices()))
        .collect()
}
