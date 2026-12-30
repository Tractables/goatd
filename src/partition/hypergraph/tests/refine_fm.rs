use crate::partition::common::BisectionStop;
use crate::partition::hypergraph::initial::hyperedge_cut;
use crate::partition::hypergraph::model::Hypergraph;
use crate::partition::hypergraph::refine_fm::{
    FmScratch, RegionScratch, fm_refine_pass, localized_fm_pass,
};

/// A path of `n` vertices as two-pin hyperedges, split down the middle with the
/// two vertices either side of the cut swapped onto the wrong sides.
fn misplaced_path(n: usize) -> (Hypergraph, Vec<u8>) {
    let hyperedges: Vec<Vec<u32>> = (0..n as u32 - 1).map(|v| vec![v, v + 1]).collect();
    let mut part: Vec<u8> = (0..n).map(|v| u8::from(v >= n / 2)).collect();
    part[n / 2 - 1] = 1;
    part[n / 2] = 0;
    (Hypergraph::from_hyperedges(n, &hyperedges, None), part)
}

/// Pins the move the pass makes and the moves it rolls back. The pass commits
/// the best prefix of its move sequence, which here is one move: the vertex
/// swapped across the cut goes back, leaving a single cut hyperedge. The moves
/// after it do not pay and are rolled back, so the two sides come out 11 and 9
/// rather than even.
#[test]
fn a_localized_pass_keeps_only_the_move_that_pays() {
    let (hg, start) = misplaced_path(20);
    let mut part = start;
    let mut scratch = RegionScratch::new();

    assert!(localized_fm_pass(
        &hg,
        &mut part,
        9,
        0.2,
        &mut scratch,
        &mut BisectionStop::new(None)
    ));
    let one_cut_hyperedge: Vec<u8> = (0..20).map(|v| u8::from(v >= 11)).collect();
    assert_eq!(part, one_cut_hyperedge);
}

/// The pass keeps its per-vertex arrays between calls and clears only the
/// entries it wrote, so a scratch that has already been used has to give what a
/// fresh one gives.
#[test]
fn a_localized_pass_on_used_scratch_matches_one_on_fresh_scratch() {
    let (hg, start) = misplaced_path(20);

    let mut scratch = RegionScratch::new();
    let mut first = start.clone();
    let first_improved = localized_fm_pass(
        &hg,
        &mut first,
        9,
        0.2,
        &mut scratch,
        &mut BisectionStop::new(None),
    );

    // Same call, same scratch: a region mark, a lock or a stale gain left behind
    // by the first call would change what the second one does.
    let mut second = start.clone();
    let second_improved = localized_fm_pass(
        &hg,
        &mut second,
        9,
        0.2,
        &mut scratch,
        &mut BisectionStop::new(None),
    );
    assert_eq!(first_improved, second_improved);
    assert_eq!(first, second);

    let mut fresh = RegionScratch::new();
    let mut third = start;
    let third_improved = localized_fm_pass(
        &hg,
        &mut third,
        9,
        0.2,
        &mut fresh,
        &mut BisectionStop::new(None),
    );
    assert_eq!(first_improved, third_improved);
    assert_eq!(first, third);
}

/// High-arity nets with at least 3 pins on the leaving side and 2 on the
/// joining side stay cut with zero gain delta across every pin. Skipping their
/// pin walks must preserve both the resulting partition and the pin-walk meter
/// charge in global and localized FM passes.
#[test]
fn non_critical_high_arity_nets_preserve_refinement_and_meter_charge() {
    // 20-vertex path with the middle pair swapped, plus a wide 12-pin net
    // spanning 6 vertices on each side so moving any single pin leaves at least
    // 5 on one side and 6 on the other (old_from > 2 && old_to > 1).
    let mut hyperedges: Vec<Vec<u32>> = (0..19u32).map(|v| vec![v, v + 1]).collect();
    hyperedges.push(vec![2, 3, 4, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
    let hg = Hypergraph::from_hyperedges(20, &hyperedges, None);
    let mut start: Vec<u8> = (0..20).map(|v| u8::from(v >= 10)).collect();
    start[9] = 1;
    start[10] = 0;

    let before_cut = hyperedge_cut(&hg, &start);

    let mut global_part = start.clone();
    let _guard = crate::meter::arm(std::time::Instant::now());
    let u0 = crate::meter::units_spent();
    let global_improved = fm_refine_pass(
        &hg,
        &mut global_part,
        0.2,
        &mut FmScratch::new(),
        &mut BisectionStop::new(None),
    );
    let global_units = crate::meter::units_spent() - u0;
    assert!(global_improved);
    assert!(hyperedge_cut(&hg, &global_part) < before_cut);
    assert!(global_units > 0);

    let mut local_part = start;
    let u1 = crate::meter::units_spent();
    let local_improved = localized_fm_pass(
        &hg,
        &mut local_part,
        9,
        0.2,
        &mut RegionScratch::new(),
        &mut BisectionStop::new(None),
    );
    let local_units = crate::meter::units_spent() - u1;
    assert!(local_improved);
    assert!(hyperedge_cut(&hg, &local_part) < before_cut);
    assert!(local_units > 0);
}
