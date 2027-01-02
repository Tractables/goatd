use crate::partition::common::balance::{
    FmBalance, balance_bounds, fm_balance, index_split, max_side_weight, repair_bisection,
    tiny_bisection,
};
use crate::partition::common::fm::{GainBuckets, MoveLog, select_move, select_region_move};
use crate::partition::common::multilevel::{
    lift_to_fine, matching_order, max_vcycles, project_to_coarse, random_bisection, shrank_enough,
};
use crate::rng::Xorshift64;

impl GainBuckets {
    fn new(n: usize) -> Self {
        let mut queue = GainBuckets::empty();
        queue.reset(n);
        queue
    }
}

#[test]
fn the_index_and_tiny_fallbacks_cover_their_exact_domains() {
    assert_eq!(index_split(0), Vec::<u8>::new());
    assert_eq!(index_split(1), vec![1]);
    assert_eq!(index_split(5), vec![0, 0, 1, 1, 1]);

    assert_eq!(tiny_bisection(0), Some(vec![]));
    assert_eq!(tiny_bisection(1), Some(vec![0]));
    assert_eq!(tiny_bisection(2), Some(vec![0, 1]));
    assert_eq!(tiny_bisection(3), None);
}

#[test]
fn bisections_project_and_lift_through_a_coarsening() {
    let mut counts = Vec::new();
    let mut coarse = Vec::new();
    project_to_coarse(
        &[0, 1, 1, 1, 0],
        &[0, 0, 1, 1, 1],
        2,
        &mut counts,
        &mut coarse,
    );
    assert_eq!(coarse, [0, 1]);

    let mut fine = Vec::new();
    lift_to_fine(&coarse, &[0, 0, 1, 1, 1], &mut fine);
    assert_eq!(fine, [0, 0, 1, 1, 1]);
}

#[test]
fn bisection_repair_enforces_nonempty_sides() {
    assert_eq!(repair_bisection(vec![0, 0, 0, 0], 0.5), [0, 0, 0, 1]);
    assert_eq!(repair_bisection(vec![0, 1, 1], 0.5), [0, 1, 1]);
}

#[test]
fn bisection_repair_moves_only_the_excess_assignments() {
    assert_eq!(
        repair_bisection(vec![0, 0, 0, 0, 0, 1], 0.0),
        [0, 0, 0, 1, 1, 1],
    );
    assert_eq!(repair_bisection(vec![0, 1, 1, 1, 1], 0.1), [0, 1, 1, 1, 0],);
}

#[test]
fn the_side_bound_is_exact_where_floating_point_rounds_up() {
    // (0.5 + 0.05) * 100.0 is 55.000000000000007 in floating point.
    assert_eq!(max_side_weight(100, 0.05), 55);
    assert_eq!(max_side_weight(20, 0.05), 11);
    assert_eq!(max_side_weight(101, 0.05), 56);
    assert_eq!(max_side_weight(1_000, 0.05), 550);
    assert_eq!(max_side_weight(100, 0.1), 60);
    assert_eq!(max_side_weight(10, 0.2), 7);
    assert_eq!(max_side_weight(100, 0.2), 70);
    assert_eq!(max_side_weight(3, 0.0), 2);
    assert_eq!(max_side_weight(10, 0.0), 5);
    assert_eq!(max_side_weight(11, 0.0), 6);
    assert_eq!(
        max_side_weight(u64::from(u32::MAX), 0.5),
        u64::from(u32::MAX)
    );
    assert_eq!(max_side_weight(u64::MAX, 0.5), u64::MAX);
    assert_eq!(balance_bounds(&[1; 100], 0.05), (45, 55));
}

#[test]
fn the_side_bound_is_exact_on_rational_and_tiny_imbalances() {
    assert_eq!(max_side_weight(6, 1.0 / 6.0), 4);
    assert_eq!(max_side_weight(60, 1.0 / 6.0), 40);
    assert_eq!(max_side_weight(600, 1.0 / 6.0), 400);
    assert_eq!(max_side_weight(14, 2.0 / 7.0), 11);
    assert_eq!(max_side_weight(140, 2.0 / 7.0), 110);
    assert_eq!(max_side_weight(30, 1.0 / 15.0), 17);
    assert_eq!(max_side_weight(300, 1.0 / 15.0), 170);
    assert_eq!(max_side_weight(22, 1.0 / 11.0), 13);
    assert_eq!(max_side_weight(120, 5.0 / 12.0), 110);
    assert_eq!(max_side_weight(100, 0.07), 57);
    assert_eq!(max_side_weight(10, 1e-12), 6);
    assert_eq!(max_side_weight(10, 1e-15), 6);
    assert_eq!(max_side_weight(10, f64::MIN_POSITIVE), 6);
    assert_eq!(max_side_weight(10, f64::from_bits(1)), 6);
    assert_eq!(max_side_weight(11, f64::from_bits(1)), 6);
    assert_eq!(max_side_weight(0, 0.25), 0);

    // Exhaustive check over all rationals p/q (1 <= q <= 60, 0 <= p <= q/2)
    // and representative multiples of q.
    for q in 1u64..=60 {
        for p in 0..=q / 2 {
            let imbalance = p as f64 / q as f64;
            for mult in [1u64, 2, 3, 10] {
                let n = q * mult;
                let exact = (n * (q + 2 * p)).div_ceil(2 * q);
                assert_eq!(
                    max_side_weight(n, imbalance),
                    exact,
                    "n={n}, imbalance={p}/{q}",
                );
            }
        }
    }

    // Monotonicity around adjacent representable f64 values, including powers
    // of two and subnormal/normal boundaries.
    let probes = [
        f64::from_bits(1),
        f64::from_bits(2),
        f64::MIN_POSITIVE,
        0.05,
        1.0 / 15.0,
        1.0 / 6.0,
        0.2,
        0.25,
        2.0 / 7.0,
        0.5_f64.next_down(),
    ];
    for x in probes {
        let lo = x.next_down();
        let hi = x.next_up();
        for n in [1u64, 6, 10, 14, 30, 60, 100, 1_000, u64::from(u32::MAX)] {
            let a = max_side_weight(n, lo);
            let b = max_side_weight(n, x);
            let c = max_side_weight(n, hi);
            assert!(a <= b && b <= c && c <= n, "n={n}, x={x:?}: {a}, {b}, {c}",);
        }
    }
}

#[test]
fn balance_bounds_and_current_weights_use_vertex_weight() {
    assert_eq!(balance_bounds(&[3, 2, 1, 2], 0.25), (2, 6));
    assert_eq!(balance_bounds(&[1, 1, 1], 0.0), (1, 2));
    assert!(fm_balance(2, &[1, 1], &[0, 1], 0.0).is_none());

    let balance =
        fm_balance(4, &[3, 2, 1, 2], &[0, 1, 1, 0], 0.25).expect("four vertices can be refined");
    assert_eq!(balance.weight, [5, 3]);
    assert_eq!(balance.min_part_weight, 2);
    assert_eq!(balance.max_part_weight, 6);
}

#[test]
fn a_random_bisection_repeats_and_never_overfills_its_first_side() {
    let weights = [5, 3, 2, 1, 1];
    let run = || random_bisection(&weights, &mut Xorshift64::from_state(17));

    let part = run();
    assert_eq!(part, run());
    let weight0: u32 = weights
        .iter()
        .zip(&part)
        .map(|(&weight, &side)| if side == 0 { weight } else { 0 })
        .sum();
    assert!(weight0 <= weights.iter().sum::<u32>() / 2);
}

#[test]
fn the_matching_order_is_degree_ascending_and_shuffles_only_inside_a_run() {
    let degrees = [3u32, 1, 2, 1, 3, 1];
    let weights = [1u32; 6];
    let order = matching_order(6, |v| degrees[v], &weights, &mut Xorshift64::from_state(17));

    let visited: Vec<u32> = order.iter().map(|&v| degrees[v]).collect();
    assert_eq!(visited, [1, 1, 1, 2, 3, 3]);
    let mut vertices = order.clone();
    vertices.sort_unstable();
    assert_eq!(vertices, [0, 1, 2, 3, 4, 5]);

    // One stream, one order.
    let repeat = matching_order(6, |v| degrees[v], &weights, &mut Xorshift64::from_state(17));
    assert_eq!(order, repeat);
}

#[test]
fn move_selection_takes_the_best_gain_and_skips_a_side_the_window_blocks() {
    let mut bq = [GainBuckets::new(4), GainBuckets::new(4)];
    bq[0].insert(0, 1);
    bq[0].insert(1, 5);
    bq[1].insert(2, 3);
    bq[1].insert(3, 5);
    let gain = [1i64, 5, 3, 5];
    let locked = [false; 4];
    let vertex_weights = [1u32; 4];

    // Both sides can move, and side 0 keeps a gain tie.
    let open = FmBalance {
        weight: [2, 2],
        min_part_weight: 1,
        max_part_weight: 3,
    };
    assert_eq!(
        select_move(&bq, &gain, &locked, &vertex_weights, &open),
        Some((1, 0, 5))
    );

    // Side 0 is at the floor, so only side 1 is searched.
    let floor = FmBalance {
        weight: [1, 3],
        min_part_weight: 1,
        max_part_weight: 3,
    };
    assert_eq!(
        select_move(&bq, &gain, &locked, &vertex_weights, &floor),
        Some((3, 1, 5))
    );

    // Both sides are at the floor and the ceiling at once: no legal move.
    let pinned = FmBalance {
        weight: [1, 1],
        min_part_weight: 1,
        max_part_weight: 1,
    };
    assert_eq!(
        select_move(&bq, &gain, &locked, &vertex_weights, &pinned),
        None
    );
}

#[test]
fn a_localized_selection_drops_what_it_locks_and_keeps_the_region_order() {
    let gain = [1i64, 7, 7, 2, 9];
    let part = [0u8, 0, 0, 1, 1];
    let vertex_weights = [1u32; 5];
    let mut locked = [false; 5];
    locked[4] = true;
    let window = FmBalance {
        weight: [3, 2],
        min_part_weight: 1,
        max_part_weight: 4,
    };

    // The region is listed 3, 1, 2, 0, 4. Vertex 4 is locked already, and the
    // gain tie between 1 and 2 goes to whichever the caller listed first.
    let mut active = vec![3, 1, 2, 0, 4];
    assert_eq!(
        select_region_move(&mut active, &gain, &locked, &part, &vertex_weights, &window),
        Some((1, 7))
    );
    assert_eq!(active, vec![3, 1, 2, 0]);

    // Moving 1 locks it, and the next call drops it without a second look.
    locked[1] = true;
    assert_eq!(
        select_region_move(&mut active, &gain, &locked, &part, &vertex_weights, &window),
        Some((2, 7))
    );
    assert_eq!(active, vec![3, 2, 0]);

    // A vertex the window blocks is no candidate but stays in the region: a
    // later move can put it back inside the window.
    let pinned = FmBalance {
        weight: [3, 3],
        min_part_weight: 3,
        max_part_weight: 3,
    };
    assert_eq!(
        select_region_move(&mut active, &gain, &locked, &part, &vertex_weights, &pinned),
        None
    );
    assert_eq!(active, vec![3, 2, 0]);
}

#[test]
fn the_coarsening_floor_and_vcycle_counts_are_read_from_here() {
    assert!(shrank_enough(100, 89));
    assert!(!shrank_enough(100, 90));
    assert!(!shrank_enough(20, 20));

    assert_eq!(max_vcycles(99), 1);
    assert_eq!(max_vcycles(100), 2);
    assert_eq!(max_vcycles(399), 2);
    assert_eq!(max_vcycles(400), 4);
}

#[test]
fn committing_moves_keeps_only_the_best_positive_prefix() {
    // Running gains -1, 2, 1: the second move is the best prefix and the third
    // is rolled back.
    let mut log = MoveLog::empty();
    log.begin(usize::MAX);
    log.record(0, -1);
    log.record(1, 3);
    log.record(2, -1);
    let mut part = vec![1, 1, 1];
    assert!(log.commit(&mut part));
    assert_eq!(part, vec![1, 1, 0]);

    log.begin(usize::MAX);
    log.record(0, -1);
    log.record(1, 1);
    let mut non_improving = vec![1, 1];
    assert!(!log.commit(&mut non_improving));
    assert_eq!(non_improving, vec![0, 0]);

    log.begin(usize::MAX);
    let mut untouched = vec![0, 1];
    assert!(!log.commit(&mut untouched));
    assert_eq!(untouched, vec![0, 1]);
}

#[test]
fn gain_buckets_track_the_best_gain_and_most_recent_tie() {
    let mut queue = GainBuckets::new(3);
    queue.insert(0, -1);
    queue.insert(1, 2);
    queue.insert(2, 2);

    assert_eq!(queue.best_satisfying(|_| true), Some(2));
    assert!(queue.contains(0) && queue.contains(1) && queue.contains(2));

    queue.update(0, 3);
    assert_eq!(queue.best_satisfying(|_| true), Some(0));
    queue.remove(0);
    assert_eq!(queue.best_satisfying(|_| true), Some(2));
    queue.remove(2);
    assert_eq!(queue.best_satisfying(|_| true), Some(1));
    queue.remove(1);
    assert_eq!(queue.best_satisfying(|_| true), None);
    queue.remove(1);
}

#[test]
fn a_gain_bucket_reused_after_it_emptied_holds_only_its_new_vertex() {
    let mut queue = GainBuckets::new(3);
    queue.insert(0, 5);
    queue.insert(1, 5);
    queue.remove(0);
    // Emptying the gain-5 bucket puts it on the free list, and the next vertex
    // filed at that gain gets it back.
    queue.remove(1);
    queue.insert(2, 5);

    assert_eq!(queue.best_satisfying(|_| true), Some(2));
    queue.remove(2);
    assert_eq!(queue.best_satisfying(|_| true), None);
}

#[test]
fn a_reset_queue_keeps_nothing_of_the_pass_before_it() {
    let mut queue = GainBuckets::new(2);
    queue.insert(0, 7);
    queue.reset(2);

    assert_eq!(queue.best_satisfying(|_| true), None);
    assert!(!queue.contains(0));
    queue.insert(1, 7);
    assert_eq!(queue.best_satisfying(|_| true), Some(1));
}

#[test]
fn gain_buckets_do_not_allocate_the_numeric_range_between_gains() {
    let mut queue = GainBuckets::new(2);
    queue.insert(0, i64::MIN);
    queue.insert(1, i64::MAX);

    assert_eq!(queue.best_satisfying(|_| true), Some(1));
    queue.remove(1);
    assert_eq!(queue.best_satisfying(|_| true), Some(0));
}

#[test]
fn gain_buckets_skip_an_ineligible_vertex_without_removing_it() {
    let mut queue = GainBuckets::new(3);
    queue.insert(0, 5);
    queue.insert(1, 4);
    queue.insert(2, 3);

    assert_eq!(queue.best_satisfying(|vertex| vertex != 0), Some(1));
    assert_eq!(queue.best_satisfying(|_| true), Some(0));
}

#[test]
fn a_pass_stalls_only_after_a_run_without_a_better_running_gain() {
    // Running gains 1, 1, 0: the first move improves, the two after it do not.
    let mut log = MoveLog::empty();
    log.begin(2);
    assert!(!log.record(0, 1));
    assert!(!log.record(1, 0));
    assert!(log.record(2, -1));

    // Running gains 0, 1, 1, 1: the improvement in the middle puts the count
    // back to zero, and `begin` leaves nothing of the pass above.
    log.begin(2);
    assert!(!log.record(0, 0));
    assert!(!log.record(1, 1));
    assert!(!log.record(2, 0));
    assert!(log.record(3, 0));
}
