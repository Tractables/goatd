use crate::partition::common::BisectionStop;
use crate::partition::graph::csr::build_csr;
use crate::partition::graph::initial::edge_cut;
use crate::partition::graph::refine_fm::{
    FmScratch, RegionScratch, fm_refine_pass, localized_fm_pass, refine_finest_level, refine_level,
};

/// A path of `n` vertices, split down the middle with the two vertices either
/// side of the cut swapped onto the wrong sides.
fn misplaced_path(n: u32) -> (Vec<(u32, u32)>, Vec<u8>) {
    let edges: Vec<(u32, u32)> = (0..n - 1).map(|v| (v, v + 1)).collect();
    let mut part: Vec<u8> = (0..n).map(|v| u8::from(v >= n / 2)).collect();
    part[(n / 2 - 1) as usize] = 1;
    part[(n / 2) as usize] = 0;
    (edges, part)
}

/// Pins the move the pass makes and the moves it rolls back. The pass commits
/// the best prefix of its move sequence, which here is one move: the vertex
/// swapped across the cut goes back, leaving a single cut edge. The moves after
/// it do not pay and are rolled back, so the two sides come out 11 and 9 rather
/// than even. Checked against the same input before the pass kept its arrays in
/// scratch: same partition.
#[test]
fn a_localized_pass_keeps_only_the_move_that_pays() {
    let (edges, start) = misplaced_path(20);
    let graph = build_csr(20, &edges);
    let mut part = start;
    let mut scratch = RegionScratch::new();
    let mut stop = BisectionStop::new(None);

    assert!(localized_fm_pass(
        &graph,
        &mut part,
        9,
        0.2,
        &mut scratch,
        &mut stop
    ));
    let one_cut_edge: Vec<u8> = (0..20).map(|v| u8::from(v >= 11)).collect();
    assert_eq!(part, one_cut_edge);
}

/// The pass keeps its per-vertex arrays between calls and clears only the
/// entries it wrote, so a scratch that has already been used has to give what a
/// fresh one gives.
#[test]
fn a_localized_pass_on_used_scratch_matches_one_on_fresh_scratch() {
    let (edges, start) = misplaced_path(20);
    let graph = build_csr(20, &edges);
    let mut stop = BisectionStop::new(None);

    let mut scratch = RegionScratch::new();
    let mut first = start.clone();
    let first_improved = localized_fm_pass(&graph, &mut first, 9, 0.2, &mut scratch, &mut stop);

    // Same call, same scratch: a region mark, a lock or a boundary answer left
    // behind by the first call would change what the second one does.
    let mut second = start.clone();
    let second_improved = localized_fm_pass(&graph, &mut second, 9, 0.2, &mut scratch, &mut stop);
    assert_eq!(first_improved, second_improved);
    assert_eq!(first, second);

    let mut fresh = RegionScratch::new();
    let mut third = start;
    let third_improved = localized_fm_pass(&graph, &mut third, 9, 0.2, &mut fresh, &mut stop);
    assert_eq!(first_improved, third_improved);
    assert_eq!(first, third);
}

/// The finest level runs a boundary scan over the whole graph and four
/// localized passes on top of what `refine_level` does, and a metered run has
/// to see them: the hypergraph sibling's identical phase reaches its data
/// through charged accessors, so an uncharged graph side made the two
/// bisectors cost different amounts for the same work.
#[test]
fn the_finest_level_charges_for_the_work_refine_level_does_not_do() {
    let (edges, start) = misplaced_path(40);
    let graph = build_csr(40, &edges);

    let mut level_part = start.clone();
    let guard = crate::meter::arm(std::time::Instant::now());
    let before_level = crate::meter::units_spent();
    refine_level(
        &graph,
        &mut level_part,
        0.2,
        &mut FmScratch::new(),
        &mut BisectionStop::new(None),
    );
    let level = crate::meter::units_spent() - before_level;

    let mut finest_part = start;
    let before_finest = crate::meter::units_spent();
    refine_finest_level(
        &graph,
        &mut finest_part,
        0.2,
        &mut FmScratch::new(),
        &mut BisectionStop::new(None),
    );
    let finest = crate::meter::units_spent() - before_finest;
    drop(guard);

    assert!(
        finest > level,
        "the finest level charged {finest} and refine_level alone {level}"
    );
}

#[test]
fn fm_refine_pass_improves_cut_and_keeps_best_prefix() {
    let (edges, start) = misplaced_path(20);
    let graph = build_csr(20, &edges);
    assert_eq!(edge_cut(&graph, &start), 3);

    let mut part = start;
    let improved = fm_refine_pass(
        &graph,
        &mut part,
        0.2,
        &mut FmScratch::new(),
        &mut BisectionStop::new(None),
    );
    assert!(improved);
    assert_eq!(edge_cut(&graph, &part), 1);
    let expected: Vec<u8> = (0..20).map(|v| u8::from(v >= 9)).collect();
    assert_eq!(part, expected);
}

#[test]
fn fm_refine_pass_rolls_back_when_cut_cannot_improve() {
    // A 10-path split cleanly down the middle already has minimum cut 1;
    // zero-gain moves must be rolled back completely.
    let edges: Vec<(u32, u32)> = (0..9).map(|v| (v, v + 1)).collect();
    let graph = build_csr(10, &edges);
    let start = vec![0, 0, 0, 0, 0, 1, 1, 1, 1, 1];
    let mut part = start.clone();

    assert!(!fm_refine_pass(
        &graph,
        &mut part,
        0.2,
        &mut FmScratch::new(),
        &mut BisectionStop::new(None),
    ));
    assert_eq!(part, start);

    // Graphs with <= 2 vertices decline immediately without touching `part`.
    let tiny = build_csr(2, &[(0, 1)]);
    let mut tiny_part = vec![0, 1];
    assert!(!fm_refine_pass(
        &tiny,
        &mut tiny_part,
        0.2,
        &mut FmScratch::new(),
        &mut BisectionStop::new(None),
    ));
    assert_eq!(tiny_part, vec![0, 1]);
}
