//! What the documentation promises between entry points, on unbudgeted runs
//! where nothing depends on the clock: one seed gives one decomposition, the
//! first of `candidates` is what `decompose` returns, the traced variants
//! return what the untraced ones do, and the trace's last best candidate has
//! the returned width.

use goatd::elimination::{Order, decompose};
use goatd::portfolio::{
    self, CandidateOutcome, PortfolioConfig, candidates, candidates_traced, decompose_traced,
};

#[path = "sweep/common.rs"]
mod common;

#[test]
fn unbudgeted_runs_agree_across_entry_points() {
    let mut rng = common::Rng(0x5eed_1212_000b);
    for round in 0..120 {
        let graph = common::random_graph(&mut rng, 25);
        let n = graph.num_vertices() as usize;
        let seed = rng.below(1000);
        let weights: Vec<u32> = (0..n).map(|_| rng.below(5) as u32).collect();
        for order in [
            Order::MinFill,
            Order::MinDegree,
            Order::NestedDissection,
            Order::MinFillSampled { weights: &weights },
            Order::MinDegreeSampled { weights: &weights },
        ] {
            let first = decompose(&graph, order, seed, None).unwrap();
            let second = decompose(&graph, order, seed, None).unwrap();
            assert_eq!(
                first, second,
                "round {round} {order:?}: same seed, two answers"
            );
        }

        let ones = vec![1; n];
        let config = PortfolioConfig::standard();
        let best = portfolio::decompose(&graph, &ones, seed, config).unwrap();
        let again = portfolio::decompose(&graph, &ones, seed, config).unwrap();
        assert_eq!(
            best, again,
            "round {round}: portfolio, same seed, two answers"
        );
        let listed = candidates(&graph, &ones, seed, config).unwrap();
        assert_eq!(
            listed[0], best,
            "round {round}: candidates[0] is not decompose"
        );
        let mut traced_best = None;
        let traced = decompose_traced(&graph, &ones, seed, config, &mut |candidate| {
            if let CandidateOutcome::Produced {
                best: true, width, ..
            } = candidate.outcome
            {
                traced_best = Some(width);
            }
        })
        .unwrap();
        assert_eq!(traced, best, "round {round}: decompose_traced differs");
        assert_eq!(
            traced_best,
            Some(best.treewidth()),
            "round {round}: the last best candidate traced is not the returned width"
        );
        let listed_traced = candidates_traced(&graph, &ones, seed, config, &mut |_| {}).unwrap();
        assert_eq!(
            listed_traced.len(),
            listed.len(),
            "round {round}: list lengths"
        );
        for (index, (with_origin, plain)) in listed_traced.iter().zip(&listed).enumerate() {
            assert_eq!(
                &with_origin.decomposition, plain,
                "round {round}: candidates_traced[{index}] differs"
            );
        }
    }
}
