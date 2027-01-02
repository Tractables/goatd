use std::time::{Duration, Instant};

use goatd::elimination::{self, Order, decompose};
use goatd::{Graph, meter};

mod common;

#[test]
fn min_fill_returns_width_at_most_twenty_nine_on_a_twenty_by_twenty_grid() {
    let graph = common::grid(20);
    let decomposition = decompose(&graph, Order::MinFill, 0, None).unwrap();

    decomposition.validate(&graph).unwrap();
    assert!(
        decomposition.treewidth() <= 29,
        "min-fill returned width {}",
        decomposition.treewidth(),
    );
}

#[test]
fn budgeted_min_fill_keeps_a_forty_by_forty_grid_compact() {
    let graph = common::grid(40);
    let _guard = meter::arm(Instant::now());
    let decomposition =
        decompose(&graph, Order::MinFill, 0, Some(Duration::from_millis(100))).unwrap();

    decomposition.validate(&graph).unwrap();
    assert!(
        decomposition.treewidth() <= 100,
        "budgeted min-fill returned width {}",
        decomposition.treewidth(),
    );
    assert!(
        decomposition.total_bag_size() <= 100_000,
        "budgeted min-fill returned total bag size {}",
        decomposition.total_bag_size(),
    );
}

#[test]
fn relative_fill_builds_tie_breaks_for_whole_and_disconnected_residuals() {
    for components in [1, 2] {
        let edges = (0..components).flat_map(|component| {
            let offset = 8 * component;
            (offset..offset + 4)
                .flat_map(move |left| (offset + 4..offset + 8).map(move |right| (left, right)))
        });
        let graph = Graph::new(8 * components, edges);
        for seed in [0, 7] {
            let tree = elimination::decompose(&graph, Order::RelativeFill, seed, None).unwrap();
            tree.validate(&graph).unwrap();
            assert_eq!(tree.treewidth(), 4);
        }
    }
}

#[test]
fn relative_fill_validates_every_five_vertex_graph() {
    let all: Vec<_> = (0..5)
        .flat_map(|u| (u + 1..5).map(move |v| (u, v)))
        .collect();
    for mask in 0..1u32 << all.len() {
        let edges: Vec<_> = all
            .iter()
            .enumerate()
            .filter_map(|(i, &edge)| (mask & (1 << i) != 0).then_some(edge))
            .collect();
        let graph = Graph::new(5, edges);
        let tree = elimination::decompose(&graph, Order::RelativeFill, 0, None).unwrap();
        tree.validate(&graph).unwrap();
    }
}
