use crate::elimination::execution::{ElimExit, ElimSink, ElimStop};
use crate::elimination::graph::EliminationGraph;
use crate::elimination::nested_dissection::*;
use crate::graph::LocalIds;
use crate::tests::td_fixture::grid_edges;

fn nested_dissection_order(
    active: &[u32],
    edges: &[(u32, u32)],
    params: &NestedDissectionParams<'_>,
    local: &mut LocalIds,
    depth: u32,
) -> Vec<u32> {
    nested_dissection_order_inner(active, edges, params, local, depth, false)
        .expect("complete fallback always produces a full order")
}

/// The parameters every test here runs under, varying only the base-case
/// threshold: no deadline, seed 0, and the balance tolerance the production
/// caller passes.
fn params<'a>(salt: &'a [u32], base_case_size: usize) -> NestedDissectionParams<'a> {
    NestedDissectionParams {
        salt,
        base_case_size,
        max_imbalance: 0.2,
        hard_deadline: None,
        base_seed: 0,
    }
}

fn test_salt(n: u32) -> Vec<u32> {
    (0..n).map(|i| i.wrapping_mul(2_654_435_761)).collect()
}

fn assert_permutation_of(order: &[u32], expected: &[u32]) {
    let mut sorted = order.to_vec();
    sorted.sort_unstable();
    assert_eq!(sorted, expected);
}

#[test]
fn empty_graph_returns_empty_order() {
    let order = nested_dissection_order(&[], &[], &params(&[], 32), &mut LocalIds::new(0), 0);
    assert!(order.is_empty());
}

#[test]
fn small_graph_falls_through_to_base_case() {
    let active = vec![0, 1, 2];
    let edges = vec![(0, 1), (0, 2), (1, 2)];
    let salt = vec![7, 3, 11];
    let order = nested_dissection_order(
        &active,
        &edges,
        &params(&salt, 32),
        &mut LocalIds::new(salt.len()),
        0,
    );
    assert_permutation_of(&order, &active);
}

#[test]
fn grid_10x10_produces_full_order() {
    let edges = grid_edges(10, 10);
    let active: Vec<u32> = (0..100).collect();
    let salt = test_salt(100);
    let order = nested_dissection_order(
        &active,
        &edges,
        &params(&salt, 8),
        &mut LocalIds::new(salt.len()),
        0,
    );
    assert_permutation_of(&order, &active);
}

#[test]
fn the_base_case_stops_at_the_hard_deadline_and_still_returns_a_full_order() {
    // The complete graph on 1,200 vertices minus a perfect matching goes
    // straight to the base case when the threshold is at least its size, the
    // way a level whose bisection came out degenerate does. It is dense but
    // not a clique, so min-fill has to score every vertex before its first
    // elimination, and that scan alone charges the meter tens of
    // milliseconds; a deadline one millisecond of work away stops the base
    // case part way. The order must still be a permutation, and the base
    // case must not have run on past the deadline. The meter is armed, so
    // this counts work and is not a race with the wall.
    let n = 1200u32;
    let active: Vec<u32> = (0..n).collect();
    let mut edges = Vec::new();
    for u in 0..n {
        for v in u + 1..n {
            if v != u + n / 2 {
                edges.push((u, v));
            }
        }
    }
    let salt = test_salt(n);

    let epoch = std::time::Instant::now();
    let _meter = crate::meter::arm(epoch);
    let deadline = epoch + std::time::Duration::from_millis(1);
    let mut params = params(&salt, n as usize);
    params.hard_deadline = Some(deadline);

    let order =
        nested_dissection_order(&active, &edges, &params, &mut LocalIds::new(salt.len()), 0);

    assert_permutation_of(&order, &active);
    let overrun = crate::meter::now().saturating_duration_since(deadline);
    assert!(
        overrun <= std::time::Duration::from_millis(2),
        "the base case ran {overrun:?} past the hard deadline"
    );
}

/// `n` vertices of which a sixteenth carry every edge. The matching pairs those
/// and leaves the rest to cross the level alone, so the first coarsening level
/// shrinks the graph by less than a tenth and the sweep declines to coarsen at
/// all: the initial partition is then grown from scratch on all `n` vertices,
/// four times, and each vertex it adds costs a scan of every vertex
/// it has not added. That is quadratic in `n`, and it is the piece the
/// recursion used to hand over without a cutoff.
fn graph_whose_coarsening_declines(n: u32) -> (u32, Vec<(u32, u32)>) {
    let connected = n / 16;
    let mut edges = Vec::new();
    for v in 0..connected {
        edges.push((v, (v + 1) % connected));
        edges.push((v, (v + 7) % connected));
    }
    (n, edges)
}

#[test]
fn a_level_stops_inside_its_bisection_instead_of_running_it_out() {
    // The wall clock is what the portfolio runs against, so this is a real
    // deadline rather than an armed meter, and the bound is loose enough for a
    // loaded machine while still being a fraction of what the uninterrupted
    // bisection costs.
    let (n, edges) = graph_whose_coarsening_declines(20_000);
    let active: Vec<u32> = (0..n).collect();
    let salt = test_salt(n);

    let mut params = params(&salt, 32);
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(50);
    params.hard_deadline = Some(deadline);

    let order =
        nested_dissection_order(&active, &edges, &params, &mut LocalIds::new(salt.len()), 0);
    let overrun = std::time::Instant::now().saturating_duration_since(deadline);

    assert_permutation_of(&order, &active);
    assert!(
        overrun <= std::time::Duration::from_millis(500),
        "the level ran {overrun:?} past the hard deadline"
    );
}

#[test]
fn a_stopped_level_still_returns_a_decomposition() {
    // The stage the portfolio calls, on a cutoff that has already been
    // reached: every level takes the fallback order, and what comes back has
    // to be bags rather than nothing, because the order is there and building
    // it costs one pass. The meter is armed, so both the cutoff and the
    // allowance that pass is given are counted in work rather than raced
    // against the wall, which an unoptimized build would lose.
    let (n, edges) = graph_whose_coarsening_declines(4_000);
    let mut graph = EliminationGraph::from_edges(n, &edges);
    let salt = test_salt(n);
    let mut bags = Vec::new();
    let mut ranks = Vec::new();
    let sink = ElimSink::new(&mut bags, &mut ranks, 0);

    let epoch = std::time::Instant::now();
    let _meter = crate::meter::arm(epoch);
    let exit = eliminate_nested_dissection(
        &mut graph,
        &salt,
        0,
        sink,
        ElimStop {
            hard_deadline: Some(epoch),
            ..ElimStop::default()
        },
        true,
    );

    assert_eq!(exit, ElimExit::Complete);
    assert_eq!(bags.len(), n as usize);
    let mut eliminated: Vec<u32> = ranks.iter().map(|&(vertex, _)| vertex).collect();
    eliminated.sort();
    assert_eq!(eliminated, (0..n).collect::<Vec<u32>>());
}

#[test]
fn a_stopped_level_aborts_when_deadline_completion_is_disabled() {
    use crate::elimination::execution::Cutoff;
    let (n, edges) = graph_whose_coarsening_declines(4_000);
    let mut graph = EliminationGraph::from_edges(n, &edges);
    let salt = test_salt(n);
    let mut bags = Vec::new();
    let mut ranks = Vec::new();
    let sink = ElimSink::new(&mut bags, &mut ranks, 0);

    let epoch = std::time::Instant::now();
    let _meter = crate::meter::arm(epoch);
    let exit = eliminate_nested_dissection(
        &mut graph,
        &salt,
        0,
        sink,
        ElimStop {
            hard_deadline: Some(epoch),
            ..ElimStop::default()
        },
        false,
    );

    assert_eq!(exit, ElimExit::DeadlineReached(Cutoff::Hard));
    assert!(bags.is_empty());
}
